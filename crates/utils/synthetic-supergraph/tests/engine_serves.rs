//! The engine loads each generated preset file and serves a GraphQL query
//! against it, with the custom connector running in this process. The query
//! runs as the graph's last role, so for every preset but the one-role ones
//! the row filters (including one across a relationship) apply.
//!
//! Engine startup grows steeply with the role count, and a debug build is
//! far slower than a release one, so the four biggest presets are ignored by
//! default and run in release on boat, one at a time so the times are not
//! inflated by each other (the As-built note,
//! `docs/adr/0005/as-built/8-synthetic-supergraph-generator.md`, has them):
//!
//! ```text
//! .github/boat/run cargo nextest run --release --locked -p synthetic-supergraph \
//!     --run-ignored all --no-capture --test-threads 1 -E 'binary(engine_serves)'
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
use synthetic_supergraph::{RowFilter, Shape, role_name, select_many_root_field};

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

async fn serves_a_query(models: usize, roles: usize) {
    let shape = Shape::new(models, roles).unwrap();
    let connector = start_connector().await;

    let dir = std::env::temp_dir().join(format!(
        "synthetic-supergraph-{}-serve-{}m-{}r",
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
    let last_actor = if (models - 1).is_multiple_of(2) {
        models - 1
    } else {
        models - 2
    };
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
    for alias in ["first", "last"] {
        let rows = body["data"][alias]
            .as_array()
            .unwrap_or_else(|| panic!("{alias} is not a list: {body}"));
        assert!(!rows.is_empty(), "{alias} has no rows: {body}");
        for row in rows {
            let movie = &row["movie"];
            assert!(movie.is_object(), "{alias}: a row without its movie: {row}");
            if let Some(filter) = filter {
                assert!(
                    row["movieId"] == filter.movie_id || movie["rating"] == filter.rating,
                    "{alias}: a row outside role {role}'s filter {filter:?}: {row}"
                );
            }
        }
    }
}

macro_rules! serves {
    ($($(#[$attribute:meta])* $name:ident: $models:expr, $roles:expr;)*) => {
        $(
            #[tokio::test(flavor = "multi_thread")]
            $(#[$attribute])*
            async fn $name() {
                serves_a_query($models, $roles).await;
            }
        )*
    };
}

serves! {
    serves_50_models_1_role: 50, 1;
    serves_50_models_10_roles: 50, 10;
    serves_50_models_20_roles: 50, 20;
    serves_500_models_1_role: 500, 1;
    #[ignore = "30 s in a debug build; run in release (see the module docs)"]
    serves_500_models_10_roles: 500, 10;
    #[ignore = "2 min in a debug build; run in release (see the module docs)"]
    serves_500_models_20_roles: 500, 20;
    serves_2000_models_1_role: 2_000, 1;
    #[ignore = "10 min in a debug build; run in release (see the module docs)"]
    serves_2000_models_10_roles: 2_000, 10;
    #[ignore = "over 18 min in a debug build; run in release (see the module docs)"]
    serves_2000_models_20_roles: 2_000, 20;
}

#[test]
fn the_tests_cover_every_preset() {
    let covered = [
        (50, 1),
        (50, 10),
        (50, 20),
        (500, 1),
        (500, 10),
        (500, 20),
        (2_000, 1),
        (2_000, 10),
        (2_000, 20),
    ];
    for shape in synthetic_supergraph::PRESETS {
        assert!(
            covered.contains(&(shape.models(), shape.roles())),
            "{shape:?}"
        );
    }
}
