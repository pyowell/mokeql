//! The engine loads each generated preset file, in both permission shapes,
//! and serves a GraphQL query against it, with the custom connector running
//! in this process. The query runs as the graph's last role, so for every
//! preset but the one-role ones the row filters apply: with the heavy shape
//! an actor model's crosses a relationship, with the light shape none does.
//!
//! Engine startup grows steeply with the role count (most steeply on the
//! heavy shape), and a debug build is far slower than a release one, so the
//! four biggest heavy presets and the two biggest light ones (2,000 models,
//! 10 and 20 roles) are ignored by default and run in release on boat
//! (`--no-capture` runs them one at a time, so the times are not inflated by
//! each other; the As-built notes,
//! `docs/adr/0005/as-built/8-synthetic-supergraph-generator.md` and
//! `docs/adr/0005/as-built/62-light-permission-shape.md`, have them):
//!
//! ```text
//! .github/boat/run cargo nextest run --release --locked -p synthetic-supergraph \
//!     --run-ignored all --no-capture -E 'binary(engine_serves)'
//! ```

#![allow(
    clippy::print_stderr,
    reason = "each test reports how long the engine took to start"
)]

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Instant;

use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::post;
use axum::{Json, Router};
use custom_connector::state::AppState;
use serde_json::{Value, json};
use synthetic_supergraph::{
    ModelKind, Permissions, RowFilter, Shape, model_kind, role_name, select_many_root_field,
};

// The engine binary's allocator, so startup times match the engine's.
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

const MB: usize = 1024 * 1024;

async fn post_query(
    State(state): State<Arc<AppState>>,
    Json(request): Json<ndc_models::QueryRequest>,
) -> custom_connector::query::Result<Json<ndc_models::QueryResponse>> {
    custom_connector::query::execute_query_request(&state, &request).map(Json)
}

async fn serve(app: Router) -> SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .unwrap();
    });
    address
}

/// The custom connector's `/query`, the only route the engine calls here,
/// with relationships on (as `ENABLE_RELATIONSHIP_SUPPORT=1` would do).
async fn start_connector() -> SocketAddr {
    let mut state = custom_connector::state::init_app_state().unwrap();
    state.enable_relationship_support = true;
    serve(
        Router::new()
            .route("/query", post(post_query))
            .with_state(Arc::new(state)),
    )
    .await
}

/// The engine on `metadata_json`, everyone authenticated as `role`.
async fn start_engine(metadata_json: &str, role: &str, label: &str) -> SocketAddr {
    let auth_config = json!({
        "version": "v3",
        "definition": { "mode": { "noAuth": { "role": role, "sessionVariables": {} } } },
    })
    .to_string();
    let start = Instant::now();
    let (resolved_metadata, auth_config) = engine::resolve_metadata(
        metadata_json,
        &auth_config,
        &metadata_resolve::configuration::Configuration::default(),
    )
    .expect("the engine resolves the generated metadata");
    let resolved = start.elapsed();
    let state = engine::build_state(
        engine_types::ExposeInternalErrors::Expose,
        auth_config,
        resolved_metadata,
        "x-mokeql-auth-mode".to_string(),
        30 * MB,
    )
    .expect("the engine builds its state from the generated metadata");
    eprintln!(
        "{label}: parse and resolve {} ms, then schema and state {} ms",
        resolved.as_millis(),
        start.elapsed().saturating_sub(resolved).as_millis()
    );
    serve(engine::get_base_routes(state, 10 * MB)).await
}

async fn serves_a_query(models: usize, roles: usize, permissions: Permissions) {
    let shape = Shape::new(models, roles)
        .unwrap()
        .with_permissions(permissions);
    let connector = start_connector().await;

    let dir = std::env::temp_dir().join(format!(
        "synthetic-supergraph-{}-serve-{}m-{}r-{permissions}",
        std::process::id(),
        models,
        roles
    ));
    let path = synthetic_supergraph::write(&dir, &shape, &format!("http://{connector}")).unwrap();
    let metadata_json = std::fs::read_to_string(&path).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();

    let role = roles - 1;
    let label = shape.file_name();
    let engine = start_engine(&metadata_json, &role_name(role), &label).await;

    // The first actor model, and the last one, so the whole graph is loaded.
    let last_actor = (0..models)
        .rev()
        .find(|&index| model_kind(index) == ModelKind::Actor)
        .unwrap();
    let query = format!(
        "query {{ \
           first: {first} {{ id movieId movie {{ id rating }} }} \
           last: {last} {{ id movieId movie {{ id rating }} crossMovie {{ id }} }} \
         }}",
        first = select_many_root_field(0),
        last = select_many_root_field(last_actor),
    );
    let start = Instant::now();
    let response = reqwest::Client::new()
        .post(format!("http://{engine}/graphql"))
        .json(&json!({ "query": query }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body: Value = response.json().await.unwrap();
    eprintln!("{label}: first query {} ms", start.elapsed().as_millis());
    assert!(body.get("errors").is_none(), "{body}");

    let filter = RowFilter::for_role(role);
    let expected = expected_actor_ids(filter, permissions);
    assert!(
        !expected.is_empty(),
        "role {role}'s filter {filter:?} matches no actor"
    );
    for alias in ["first", "last"] {
        let rows = body["data"][alias]
            .as_array()
            .unwrap_or_else(|| panic!("{alias} is not a list: {body}"));
        for row in rows {
            assert!(
                row["movie"].is_object(),
                "{alias}: a row without its movie: {row}"
            );
        }
        let mut ids: Vec<i64> = rows.iter().map(|row| row["id"].as_i64().unwrap()).collect();
        ids.sort_unstable();
        assert_eq!(
            ids, expected,
            "{alias}: role {role}, filter {filter:?}: {body}"
        );
    }
}

/// The actor ids a role with `filter` sees, worked out from the custom
/// connector's own data: every actor for `admin`; otherwise the actors whose
/// movie id is `filter.movie_id`, or, with the heavy shape only, whose
/// movie's rating is `filter.rating`.
fn expected_actor_ids(filter: Option<RowFilter>, permissions: Permissions) -> Vec<i64> {
    let state = custom_connector::state::init_app_state().unwrap();
    let rating = |movie_id: &Value| {
        let movie_id = i32::try_from(movie_id.as_i64().unwrap()).unwrap();
        state
            .movies
            .get(&movie_id)
            .map(|movie| movie.get("rating").unwrap().clone())
    };
    let mut ids: Vec<i64> = state
        .actors
        .values()
        .filter(|actor| {
            filter.is_none_or(|filter| {
                let movie_id = actor.get("movie_id").unwrap();
                *movie_id == filter.movie_id
                    || (permissions == Permissions::Heavy
                        && rating(movie_id).is_some_and(|r| r == filter.rating))
            })
        })
        .map(|actor| actor.get("id").unwrap().as_i64().unwrap())
        .collect();
    ids.sort_unstable();
    ids
}

macro_rules! serves {
    ($($(#[$attribute:meta])* $name:ident: $models:expr, $roles:expr, $permissions:ident;)*) => {
        $(
            #[tokio::test(flavor = "multi_thread")]
            $(#[$attribute])*
            async fn $name() {
                serves_a_query($models, $roles, Permissions::$permissions).await;
            }
        )*
        const COVERED: &[(usize, usize, Permissions)] =
            &[$(($models, $roles, Permissions::$permissions)),*];
    };
}

serves! {
    serves_50_models_1_role: 50, 1, Heavy;
    serves_50_models_10_roles: 50, 10, Heavy;
    serves_50_models_20_roles: 50, 20, Heavy;
    serves_500_models_1_role: 500, 1, Heavy;
    #[ignore = "slow in a debug build; run in release (see the module docs)"]
    serves_500_models_10_roles: 500, 10, Heavy;
    #[ignore = "slow in a debug build; run in release (see the module docs)"]
    serves_500_models_20_roles: 500, 20, Heavy;
    serves_2000_models_1_role: 2_000, 1, Heavy;
    #[ignore = "slow in a debug build; run in release (see the module docs)"]
    serves_2000_models_10_roles: 2_000, 10, Heavy;
    #[ignore = "slow in a debug build; run in release (see the module docs)"]
    serves_2000_models_20_roles: 2_000, 20, Heavy;

    serves_light_50_models_1_role: 50, 1, Light;
    serves_light_50_models_10_roles: 50, 10, Light;
    serves_light_50_models_20_roles: 50, 20, Light;
    serves_light_500_models_1_role: 500, 1, Light;
    serves_light_500_models_10_roles: 500, 10, Light;
    serves_light_500_models_20_roles: 500, 20, Light;
    serves_light_2000_models_1_role: 2_000, 1, Light;
    #[ignore = "slow in a debug build; run in release (see the module docs)"]
    serves_light_2000_models_10_roles: 2_000, 10, Light;
    #[ignore = "slow in a debug build; run in release (see the module docs)"]
    serves_light_2000_models_20_roles: 2_000, 20, Light;
}

#[test]
fn the_tests_cover_every_preset_in_both_permission_shapes() {
    for permissions in Permissions::ALL {
        for shape in synthetic_supergraph::presets(permissions) {
            assert!(
                COVERED.contains(&(shape.models(), shape.roles(), permissions)),
                "{shape:?}"
            );
        }
    }
    assert_eq!(COVERED.len(), 2 * synthetic_supergraph::PRESETS.len());
}
