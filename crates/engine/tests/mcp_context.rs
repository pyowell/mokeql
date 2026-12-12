//! Mixed metadata through the same startup and MCP catalog as the server.
use engine_types::ExposeInternalErrors;
use serde_json::{Value, json};

const NOTES: &str = include_str!("mokeql_names/metadata.json");

fn start(graph: &str, objects: Vec<Value>, config: Value) -> anyhow::Result<engine::EngineState> {
    let mut metadata: Value = serde_json::from_str(graph)?;
    metadata["subgraphs"][0]["objects"]
        .as_array_mut()
        .unwrap()
        .extend(objects);
    let mut config_object = json!({"kind":"McpConfig","version":"v1"});
    config_object["definition"] = config;
    metadata["supergraph"] = json!({"objects":[config_object]});
    engine::EngineState::from_metadata(
        &metadata.to_string(),
        r#"{"version":"v3","definition":{"mode":{"noAuth":{"role":"user","sessionVariables":{}}}}}"#,
        &metadata_resolve::configuration::Configuration::default(),
        ExposeInternalErrors::Censor,
        mokeql_brand::AUTH_MODE_HEADER.to_lowercase(),
        1024 * 1024,
    )
}

fn context(definition: Value) -> Value {
    let mut object = json!({"kind":"AgentContext","version":"v1"});
    object["definition"] = definition;
    object
}

#[test]
fn mixed_metadata_binds_in_the_declaring_subgraph() {
    let notes = context(json!({"target":{"model":"Notes"},"summary":"Notebook entries"}));
    let terms = json!({"kind":"Glossary","version":"v1","definition":{
        "name":"writing","terms":[{"term":"Entry","definition":"One note",
            "relatesTo":[{"model":"Notes","field":"id"}]}]
    }});
    start(NOTES, vec![notes.clone(), terms.clone()], json!({})).unwrap();
    let mut missing = terms;
    missing["definition"]["terms"][0]["relatesTo"][0]["field"] = json!("missing");
    let error = start(NOTES, vec![notes, missing], json!({}))
        .err()
        .unwrap()
        .to_string();
    assert!(
        error.contains("Glossary")
            && error.contains("terms[0].relatesTo[0]")
            && error.contains("missing"),
        "{error}"
    );
}

#[test]
fn registry_names_the_object_and_path_for_unknown_definition_keys() {
    for (kind, object, config) in [
        ("McpConfig", vec![], json!({"maxRotws":2})),
        (
            "AgentContext",
            vec![context(json!({"target":{"model":"Notes"},"maxRotws":2}))],
            json!({}),
        ),
        (
            "Glossary",
            vec![
                json!({"kind":"Glossary","version":"v1","definition":{"name":"writing","terms":[],"maxRotws":2}}),
            ],
            json!({}),
        ),
    ] {
        let error = start(NOTES, object, config).err().unwrap().to_string();
        assert!(
            error.contains(kind)
                && error.contains("objects[")
                && error.contains(".definition")
                && error.contains("maxRotws"),
            "{error}"
        );
    }
}

fn actors() -> Value {
    let mut graph: Value =
        serde_json::from_str(include_str!("mcp_aggregates/actors.json")).unwrap();
    let connector: Value = serde_json::from_str(include_str!(
        "execute/common_metadata/custom_connector_v02_schema.json"
    ))
    .unwrap();
    graph["subgraphs"]
        .as_array_mut()
        .unwrap()
        .extend_from_slice(connector["subgraphs"].as_array().unwrap());
    graph
}

fn example() -> Vec<Value> {
    let guide = include_str!("../../../docs/metadata/agent-context-glossary.md");
    serde_json::from_str(
        guide
            .split_once("```json")
            .unwrap()
            .1
            .split_once("```")
            .unwrap()
            .0,
    )
    .unwrap()
}

#[test]
fn documented_guardrails_load_but_a_hidden_required_field_stops_startup() {
    let graph = actors().to_string();
    let mut objects = example();
    start(&graph, objects.clone(), json!({})).unwrap();
    objects[0]["definition"]["guardrails"]["requiredFilters"] = json!(["name"]);
    let err = start(&graph, objects, json!({})).err().unwrap().to_string();
    assert!(
        err.contains("AgentContext") && err.contains("requiredFilters[0]") && err.contains("user"),
        "{err}"
    );
}

const ARTICLES: &str = include_str!("../../jsonapi/tests/static/metadata.json");

fn article_contexts() -> Vec<Value> {
    vec![
        context(
            json!({"target":{"type":"Article"},"summary":"Published stories","fields":{"article_id":{"meaning":"Story number","unit":"serial","synonyms":["reference"]}}}),
        ),
        context(
            json!({"target":{"relationship":{"sourceType":"Article","name":"Author"}},"summary":"Credited writer"}),
        ),
        context(
            json!({"target":{"command":"get_article_by_id"},"summary":"Find a story","arguments":{"article_id":"Story number"}}),
        ),
    ]
}

#[test]
fn qualified_targets_are_unique_and_must_exist() {
    let objects = article_contexts();
    start(ARTICLES, objects.clone(), json!({})).unwrap();
    for (object, needle) in [
        (objects[0].clone(), "duplicate"),
        (
            context(json!({"target":{"model":"Articles"},"summary":"  "})),
            "definition.summary",
        ),
        (
            context(json!({"target":{"model":"Articles"},"fields":{"title":{"meaning":""}}})),
            "definition.fields.title.meaning",
        ),
        (
            context(
                json!({"target":{"model":"Articles"},"outsideDocs":[{"title":"Guide","url":"https://example.org","scope":[{"model":"Articles"},{"bad":"value"}]}]}),
            ),
            "outsideDocs[0].scope[1]",
        ),
        (
            context(json!({"target":{"model":"Articles","type":"Article"}})),
            "definition",
        ),
        (context(json!({"target":{"model":"Absent"}})), "Absent"),
        (context(json!({"target":{"command":"Absent"}})), "Absent"),
        (context(json!({"target":{"type":"Absent"}})), "Absent"),
        (
            context(json!({"target":{"relationship":{"sourceType":"Article","name":"Absent"}}})),
            "Absent",
        ),
        (
            context(json!({"target":{"model":"Articles"},"guardrails":{"maxRows":0}})),
            "maxRows",
        ),
        (
            context(json!({"target":{"command":"get_latest_article"},"guardrails":{"maxRows":3}})),
            "guardrails",
        ),
        (
            context(
                json!({"target":{"model":"Articles"},"guardrails":{"requiredFilters":["missing"]}}),
            ),
            "requiredFilters",
        ),
        (
            context(
                json!({"target":{"model":"Articles"},"outsideDocs":[{"title":"Unscoped","url":"https://example.org"}]}),
            ),
            "scope",
        ),
        (
            json!({"kind":"AgentContext","version":"v2","definition":{}}),
            "v2",
        ),
    ] {
        let mut bad = objects.clone();
        bad.push(object);
        let err = start(ARTICLES, bad, json!({})).err().unwrap().to_string();
        assert!(
            err.contains("AgentContext")
                && err.contains("$.subgraphs[0].objects[")
                && err.contains(needle),
            "{err}"
        );
    }
}

#[test]
fn a_context_uri_needs_one_model_per_role() {
    let mut graph: Value = serde_json::from_str(NOTES).unwrap();
    let mut second = graph["subgraphs"][0].clone();
    second["name"] = json!("second");
    for object in second["objects"].as_array_mut().unwrap() {
        object["definition"]
            .as_object_mut()
            .unwrap()
            .remove("graphql");
    }
    graph["subgraphs"].as_array_mut().unwrap().push(second);
    let object = context(json!({"target":{"model":"Notes"},"summary":"First subgraph"}));
    let err = start(&graph.to_string(), vec![object.clone()], json!({}))
        .err()
        .unwrap()
        .to_string();
    assert!(
        err.contains("AgentContext") && err.contains("ambiguous") && err.contains("Notes"),
        "{err}"
    );
    start(
        &graph.to_string(),
        vec![object],
        json!({"exposure":{"exclude":["second:*"]}}),
    )
    .unwrap();
}

#[test]
fn document_links_need_a_host() {
    let docs = json!([{"title":"Missing host","url":"https://?q","global":true}]);
    let err = start(
        NOTES,
        vec![context(
            json!({"target":{"model":"Notes"},"outsideDocs":docs}),
        )],
        json!({}),
    )
    .err()
    .unwrap()
    .to_string();
    assert!(err.contains("outsideDocs[0].url"), "{err}");
}
