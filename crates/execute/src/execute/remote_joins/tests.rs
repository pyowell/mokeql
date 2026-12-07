//! Sibling remote joins against a stub connector whose responses are delayed: the
//! right-hand sides are fetched at once, and the merged rows and the error are the
//! same as when the siblings run one after another.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use indexmap::IndexMap;
use serde_json::{Value, json};

use engine_types::HttpContext;
use metadata_resolve::{
    DataConnectorLink, LifecyclePluginConfigs, NdcColumnForComparison, QualifiedBaseType,
    QualifiedTypeName, QualifiedTypeReference, ResolvedLifecyclePreResponsePluginHooks,
};
use open_dds::data_connector::{
    CollectionName, DataConnectorColumnName, DataConnectorOperatorName,
};
use open_dds::types::{FieldName, InbuiltType};
use plan_types::{
    JoinLocations, JoinNode, Location, ProcessResponseAs, QueryExecutionPlan, QueryNode,
    RemoteJoin, RemoteJoinFieldMapping, RemoteJoinType, SourceFieldAlias, TargetField,
};

use super::{Session, execute_join_locations};
use crate::error;

/// The join key every row carries, on both sides.
const KEY: &str = "__id";

/// A stub NDC connector: `POST /query` answers each variable set with one row
/// `{"__id": <value>, "name": "<collection>-<value>"}`, after the delay of the
/// request's collection, or fails with status 500 for the failing collections.
#[derive(Default)]
struct Stub {
    delays: HashMap<String, Duration>,
    failing: Vec<String>,
    in_flight: AtomicUsize,
    most_in_flight: AtomicUsize,
    collections: Mutex<Vec<String>>,
}

async fn stub_query(State(stub): State<Arc<Stub>>, Json(request): Json<Value>) -> Response {
    let collection = request["collection"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    stub.collections.lock().unwrap().push(collection.clone());
    let now = stub.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
    stub.most_in_flight.fetch_max(now, Ordering::SeqCst);
    if let Some(delay) = stub.delays.get(&collection) {
        tokio::time::sleep(*delay).await;
    }
    stub.in_flight.fetch_sub(1, Ordering::SeqCst);
    if stub.failing.contains(&collection) {
        let failed = format!("failed {collection}");
        let body = json!({"message": failed, "details": failed});
        return (StatusCode::INTERNAL_SERVER_ERROR, Json(body)).into_response();
    }
    let row_sets: Vec<Value> = request["variables"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
        .map(|variables| {
            let value = &variables[format!("$field_{KEY}")];
            json!({"rows": [{KEY: value, "name": format!("{collection}-{value}")}]})
        })
        .collect();
    Json(Value::Array(row_sets)).into_response()
}

/// Starts the stub on a free local port; returns it and its connector link.
async fn start_stub(stub: Stub) -> (Arc<Stub>, Arc<DataConnectorLink>) {
    let stub = Arc::new(stub);
    let app = Router::new()
        .route("/query", post(stub_query))
        .with_state(stub.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let link: DataConnectorLink = serde_json::from_value(json!({
        "name": {"name": "stub"},
        "url": {"singleUrl": format!("http://{address}/")},
        "headers": {},
        "capabilities": {"supported_ndc_version": "V02", "supports_query_variables": true}
    }))
    .unwrap();
    (stub, Arc::new(link))
}

/// A remote join to `collection`, keyed on `__id` on both sides, with the joins
/// of `sub_tree` on its rows.
fn remote(link: &Arc<DataConnectorLink>, collection: &str, sub_tree: JoinLocations) -> Location {
    let key = FieldName::new(open_dds::identifier!("__id"));
    let target_ndc_execution = QueryExecutionPlan {
        query_node: QueryNode {
            limit: None,
            offset: None,
            order_by: None,
            predicate: None,
            aggregates: None,
            fields: None,
            group_by: None,
        },
        collection: CollectionName::from(collection),
        arguments: BTreeMap::new(),
        collection_relationships: BTreeMap::new(),
        variables: None,
        data_connector: link.clone(),
    };
    let mapping = RemoteJoinFieldMapping {
        source_field_alias: SourceFieldAlias(KEY.to_owned()),
        source_field_type: QualifiedTypeReference {
            underlying_type: QualifiedBaseType::Named(QualifiedTypeName::Inbuilt(InbuiltType::Int)),
            nullable: true,
        },
        target_field: TargetField::ModelField(
            key.clone(),
            NdcColumnForComparison {
                column: DataConnectorColumnName::from(KEY),
                equal_operator: DataConnectorOperatorName::from("_eq"),
            },
        ),
    };
    Location {
        join_node: JoinNode::Remote(Box::new(RemoteJoin {
            target_data_connector: link.clone(),
            target_ndc_execution,
            join_mapping: BTreeMap::from([(key, mapping)]),
            object_type_field_mappings: BTreeMap::new(),
            process_response_as: ProcessResponseAs::Object { is_nullable: true },
            remote_join_type: RemoteJoinType::ToModel,
        })),
        rest: sub_tree,
    }
}

fn locations<const N: usize>(locations: [(&str, Location); N]) -> JoinLocations {
    JoinLocations {
        locations: locations
            .into_iter()
            .map(|(alias, location)| (alias.to_owned(), location))
            .collect::<IndexMap<_, _>>(),
    }
}

/// Three left-hand rows, keys 1 to 3, decoded raw as a connector's response is.
fn lhs_rows() -> rowset_writer::RawResponse {
    let body = json!([{"rows": [
        {KEY: 1, "title": "one"},
        {KEY: 2, "title": "two"},
        {KEY: 3, "title": "three"}
    ]}]);
    rowset_writer::RawResponse::decode(serde_json::to_vec(&body).unwrap()).unwrap()
}

/// The rows as typed rowsets, in JSON.
fn to_json(rows: &rowset_writer::RawResponse) -> Value {
    serde_json::to_value(rows.clone().into_rowsets().unwrap()).unwrap()
}

async fn run_joins(
    rows: &mut rowset_writer::RawResponse,
    join_locations: &JoinLocations,
) -> Result<(), error::FieldError> {
    let http_context = HttpContext {
        client: reqwest::Client::new(),
        ndc_response_size_limit: None,
        ndc_flights: None,
    };
    let plugins = LifecyclePluginConfigs {
        pre_parse_plugins: Vec::new(),
        pre_response_plugins: ResolvedLifecyclePreResponsePluginHooks::new(),
        pre_route_plugins: Vec::new(),
        pre_ndc_request_plugins: BTreeMap::new(),
        pre_ndc_response_plugins: BTreeMap::new(),
    };
    let session = Session {
        role: open_dds::permissions::Role::new("admin"),
        variables: serde_json::from_value(json!({})).unwrap(),
    };
    execute_join_locations(
        &http_context,
        &plugins,
        &session,
        &http::HeaderMap::new(),
        "test",
        rows,
        &ProcessResponseAs::Array { is_nullable: false },
        join_locations,
        None,
    )
    .await
}

const SLOW: Duration = Duration::from_millis(600);
const MEDIUM: Duration = Duration::from_millis(400);
const FAST: Duration = Duration::from_millis(200);

/// The three siblings `a` (with a nested join `n` on its rows), `b` and `c`.
fn siblings(link: &Arc<DataConnectorLink>) -> [(&'static str, Location); 3] {
    let nested = locations([("n", remote(link, "n", JoinLocations::new()))]);
    [
        ("a", remote(link, "a", nested)),
        ("b", remote(link, "b", JoinLocations::new())),
        ("c", remote(link, "c", JoinLocations::new())),
    ]
}

#[tokio::test]
async fn sibling_remote_joins_overlap_and_merge_as_one_after_another() {
    let delays = HashMap::from([
        ("a".to_owned(), FAST),
        ("b".to_owned(), SLOW),
        ("c".to_owned(), MEDIUM),
        ("n".to_owned(), FAST),
    ]);
    let (stub, link) = start_stub(Stub {
        delays,
        ..Stub::default()
    })
    .await;

    // All three siblings in one join tree: fetched at once.
    let mut together = lhs_rows();
    let started = Instant::now();
    run_joins(&mut together, &locations(siblings(&link)))
        .await
        .unwrap();
    let together_time = started.elapsed();
    assert_eq!(stub.most_in_flight.load(Ordering::SeqCst), 3);

    // Each sibling in a tree of its own, one after another: the order the
    // siblings ran in before.
    stub.most_in_flight.store(0, Ordering::SeqCst);
    let mut one_by_one = lhs_rows();
    let started = Instant::now();
    for sibling in siblings(&link) {
        run_joins(&mut one_by_one, &locations([sibling]))
            .await
            .unwrap();
    }
    let one_by_one_time = started.elapsed();
    assert_eq!(stub.most_in_flight.load(Ordering::SeqCst), 1);

    assert_eq!(to_json(&together), to_json(&one_by_one));

    // The slowest path is `a` then its nested `n` (400 ms) or `b` (600 ms), so
    // near 600 ms; one after another, the sum: 200 + 200 + 600 + 400 = 1,400 ms.
    // The bound halfway between them leaves 400 ms for a loaded runner; the
    // in-flight counts above already show the overlap without timing.
    let slowest = SLOW;
    let sum = FAST + FAST + SLOW + MEDIUM;
    assert!(
        together_time >= slowest && together_time < slowest + (sum - slowest) / 2,
        "together took {together_time:?}, not near the slowest sibling's {slowest:?} (sum {sum:?})"
    );
    assert!(
        one_by_one_time >= sum,
        "one by one took {one_by_one_time:?}, less than the sum {sum:?}"
    );

    // The rows themselves: every sibling and the nested join, in place. A
    // joined value is its `RowSet` as JSON.
    let row = |key: i64, collection: &str| json!({KEY: key, "name": format!("{collection}-{key}")});
    let row_set = |rows: Value| {
        serde_json::to_value(
            serde_json::from_value::<ndc_models::RowSet>(json!({"rows": rows})).unwrap(),
        )
        .unwrap()
    };
    let rows: Vec<Value> = (1..=3)
        .zip(["one", "two", "three"])
        .map(|(key, title)| {
            let mut a = row(key, "a");
            a["n"] = row_set(json!([row(key, "n")]));
            json!({
                KEY: key,
                "title": title,
                "a": row_set(json!([a])),
                "b": row_set(json!([row(key, "b")])),
                "c": row_set(json!([row(key, "c")]))
            })
        })
        .collect();
    let together = to_json(&together);
    assert_eq!(together[0]["rows"], Value::Array(rows), "{together:#}");
}

#[tokio::test]
async fn the_first_failing_sibling_in_order_gives_the_error() {
    // `b` fails late and `c` fails early; `b` comes first, so its error wins,
    // as when the siblings ran one after another.
    let delays = HashMap::from([("b".to_owned(), SLOW)]);
    let (stub, link) = start_stub(Stub {
        delays,
        failing: vec!["b".to_owned(), "c".to_owned()],
        ..Stub::default()
    })
    .await;

    let mut rows = lhs_rows();
    let error = run_joins(&mut rows, &locations(siblings(&link)))
        .await
        .unwrap_err();
    let error = format!("{error:?}");
    assert!(error.contains("failed b"), "{error}");
    assert!(!error.contains("failed c"), "{error}");

    let mut collections = stub.collections.lock().unwrap().clone();
    collections.sort();
    assert_eq!(collections, ["a", "b", "c", "n"]);
}

/// Left-hand rows with a local relationship `rel` whose rows carry the join key;
/// the second row's relationship has the rows given.
fn lhs_with_relationship(second_rows: &Value) -> rowset_writer::RawResponse {
    let body = json!([{"rows": [
        {KEY: 1, "rel": {"rows": [{KEY: 1}, {KEY: 2}]}},
        {KEY: 2, "rel": {"rows": second_rows}}
    ]}]);
    rowset_writer::RawResponse::decode(serde_json::to_vec(&body).unwrap()).unwrap()
}

/// A remote join `a` below the local relationship `rel`.
fn below_relationship(link: &Arc<DataConnectorLink>) -> JoinLocations {
    locations([(
        "rel",
        Location {
            join_node: JoinNode::Local(plan_types::LocationKind::LocalRelationship),
            rest: locations([("a", remote(link, "a", JoinLocations::new()))]),
        },
    )])
}

#[tokio::test]
async fn a_remote_join_below_a_local_relationship_is_recorded_for_its_rows() {
    let (_stub, link) = start_stub(Stub::default()).await;
    let mut rows = lhs_with_relationship(&json!([{KEY: 3}]));
    run_joins(&mut rows, &below_relationship(&link))
        .await
        .unwrap();
    assert!(!rows.joins().is_empty());

    // The typed rows (JSON:API's) are upstream's: the relationship's `RowSet`
    // parsed, each of its rows given the joined `RowSet`, and written back.
    let joined = |key: i64| {
        serde_json::to_value(
            serde_json::from_value::<ndc_models::RowSet>(
                json!({"rows": [{KEY: key, "name": format!("a-{key}")}]}),
            )
            .unwrap(),
        )
        .unwrap()
    };
    let rel = |keys: &[i64]| {
        serde_json::to_value(
            serde_json::from_value::<ndc_models::RowSet>(json!({
                "rows": keys.iter().map(|&key| json!({KEY: key, "a": joined(key)})).collect::<Vec<_>>()
            }))
            .unwrap(),
        )
        .unwrap()
    };
    let rows = to_json(&rows);
    assert_eq!(
        rows[0]["rows"],
        json!([{KEY: 1, "rel": rel(&[1, 2])}, {KEY: 2, "rel": rel(&[3])}]),
        "{rows:#}"
    );
}

#[tokio::test]
async fn a_local_relationship_with_null_rows_fails_the_join_as_before() {
    // Upstream's join failed when it met a local relationship whose rows were
    // null on its way to the rows to join into; the join still does.
    let (_stub, link) = start_stub(Stub::default()).await;
    let mut rows = lhs_with_relationship(&Value::Null);
    let error = run_joins(&mut rows, &below_relationship(&link))
        .await
        .unwrap_err();
    let error = format!("{error:?}");
    assert!(error.contains("expected row; encountered null"), "{error}");
}
