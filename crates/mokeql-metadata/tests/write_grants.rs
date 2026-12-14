use metadata_resolve::{CommandWithPermissions, Metadata, configuration::Configuration};
use open_dds::permissions::Role;
use serde_json::{Value, json};

const GRAPH: &str = include_str!("../../jsonapi/tests/static/metadata.json");

fn parse(config: Value) -> anyhow::Result<(open_dds::Metadata, mokeql_metadata::Extensions)> {
    let mut graph: Value = serde_json::from_str(GRAPH)?;
    let mut object = json!({"kind":"McpConfig", "version":"v1"});
    object["definition"] = config;
    graph["supergraph"]["objects"]
        .as_array_mut()
        .unwrap()
        .push(object);
    mokeql_metadata::parse(&graph.to_string())
}

#[test]
fn write_procedures_are_optional_and_role_only() {
    let entries = json!([grant(UPDATE)]);
    for list in [entries.clone(), json!([])] {
        parse(json!({"roles":{"admin":{"writeProcedures":list}}})).unwrap();
    }
    assert!(parse(json!({"writeProcedures":entries})).is_err());
}

#[test]
fn grants_require_named_fields_and_non_null_values() {
    for list in [
        Value::Null,
        json!({}),
        json!([null]),
        json!([{"command":"a:b"}]),
        json!([{"command":"a:b","touches":null}]),
        json!([{"command":"a:b","touches":["a:C"],"destructive":null}]),
        json!([{"command":"a:b","touches":["a:C"],"destructive":"false"}]),
        json!([{"command":"a:b","touches":["a:C"],"extra":true}]),
        json!([["a:b", ["a:C"], false]]),
    ] {
        assert!(
            parse(json!({"roles":{"admin":{"writeProcedures":list}}})).is_err(),
            "{list}"
        );
    }
}

#[test]
fn repeated_keys_cannot_replace_a_grant_or_its_policy() {
    for roles in [
        r#"{"admin":{"writeProcedures":[],"writeProcedures":[]}}"#,
        r#"{"admin":{"writeProcedures":[]},"admin":{}}"#,
        r#"{"admin":{"writeProcedures":[{"command":"a:b","touches":["a:C"],"destructive":true,"destr\u0075ctive":false}]}}"#,
        r#"{"admin":{"writeProcedures":[]}},"roles":{}"#,
    ] {
        let input = format!(
            r#"{{"version":"v2","supergraph":{{"objects":[
            {{"kind":"McpConfig","version":"v1","definition":{{"roles":{roles}}}}}
        ]}}}}"#
        );
        let error = mokeql_metadata::parse(&input).unwrap_err().to_string();
        assert!(error.contains("duplicate"), "{error}");
    }
}

const UPDATE: &str = "default:update_article_title_by_id";

fn grant(command: &str) -> Value {
    json!({"command": command, "touches":["default:Articles"]})
}

fn fixture(config: Value) -> anyhow::Result<(Metadata, mokeql_metadata::Extensions)> {
    let (graph, extensions) = parse(config)?;
    let (metadata, _) = metadata_resolve::resolve(graph, &Configuration::default()).unwrap();
    Ok((metadata, extensions))
}

fn procedure(metadata: &mut Metadata) -> &mut CommandWithPermissions {
    metadata
        .commands
        .values_mut()
        .find(|c| {
            let name = &c.command.name;
            format!("{}:{}", name.subgraph, name.name) == UPDATE
        })
        .unwrap()
}

fn load(config: Value) -> anyhow::Result<mokeql_metadata::Resolved> {
    let (metadata, extensions) = fixture(config)?;
    extensions.resolve(&metadata)
}

#[test]
fn only_explicit_exposed_procedures_with_execution_permission_qualify() {
    for (role, command, reason) in [
        ("admin", "default:missing", "unknown command"),
        (
            "admin",
            "default:Update_article_title_by_id",
            "unknown command",
        ),
        ("admin", "default:*", "subgraph:name"),
        ("admin", "update_article_title_by_id", "subgraph:name"),
        ("admin", "default:get_article_by_id", "procedure"),
        ("user_1", UPDATE, "CommandPermissions"),
        ("missing", UPDATE, "unknown role"),
    ] {
        let error = load(json!({"roles":{(role):{"writeProcedures":[grant(command)]}}}))
            .unwrap_err()
            .to_string();
        assert!(error.contains(role) && error.contains(reason), "{error}");
    }
    for config in [
        json!({"exposure":{"exclude":[UPDATE]},"roles":{"admin":{"exposure":{"include":["*"]},"writeProcedures":[grant(UPDATE)]}}}),
        json!({"roles":{"admin":{"exposure":{"include":["default:Articles"]},"writeProcedures":[grant(UPDATE)]}}}),
    ] {
        let error = load(config).unwrap_err().to_string();
        assert!(
            error.contains("exposure") && error.contains(UPDATE),
            "{error}"
        );
    }
}

#[test]
fn explicit_denial_of_execution_blocks_a_write_grant() {
    let (mut metadata, extensions) =
        fixture(json!({"roles":{"admin":{"writeProcedures":[grant(UPDATE)]}}})).unwrap();
    procedure(&mut metadata)
        .permissions
        .by_role
        .get_mut(&Role::new("admin"))
        .unwrap()
        .allow_execution = false;

    let error = extensions.resolve(&metadata).unwrap_err().to_string();
    assert!(
        error.contains("CommandPermissions") && error.contains(UPDATE),
        "{error}"
    );
}

#[test]
fn effects_require_distinct_known_models_and_one_grant_per_command() {
    for (touches, reason) in [
        (json!([]), "nonempty"),
        (json!([""]), "subgraph:name"),
        (json!(["default:articles"]), "unknown model"),
        (json!(["default:Articles", "default:Articles"]), "duplicate"),
        (
            json!(["default:Articles", "other:Articles"]),
            "unknown model",
        ),
    ] {
        let error = load(json!({"roles":{"admin":{"writeProcedures":[
            {"command":UPDATE,"touches":touches}
        ]}}}))
        .unwrap_err()
        .to_string();
        assert!(
            error.contains("touches") && error.contains(reason),
            "{error}"
        );
    }
    let error = load(json!({"roles":{"admin":{"writeProcedures":[grant(UPDATE),grant(UPDATE)]}}}))
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("duplicate") && error.contains(UPDATE),
        "{error}"
    );
}

#[test]
fn effects_are_canonical_across_roles_before_checking_connector_safety() {
    let mut other = grant(UPDATE);
    other["touches"] = json!(["default:Authors", "default:Articles"]);
    for (second, expected) in [
        (grant(UPDATE), "conflicting"),
        (
            json!({"command":UPDATE,"destructive":false,"touches":["default:Articles","default:Authors"]}),
            "conflicting",
        ),
        (
            json!({"command":UPDATE,"destructive":true,"touches":["default:Articles","default:Authors"]}),
            "connector",
        ),
    ] {
        let (mut metadata, extensions) = fixture(json!({"roles":{
            "admin":{"writeProcedures":[other]},
            "user_1":{"writeProcedures":[second]}
        }}))
        .unwrap();
        let permissions = &mut procedure(&mut metadata).permissions.by_role;
        let permission = permissions[&Role::new("admin")].clone();
        permissions.insert(Role::new("user_1"), permission);
        let error = extensions.resolve(&metadata).unwrap_err().to_string();
        assert!(
            error.contains(expected) && error.contains(UPDATE),
            "{error}"
        );
    }
}

#[test]
fn existing_connectors_cannot_attest_to_safe_writes_or_additive_effects() {
    for (entry, reason) in [
        (grant(UPDATE), "connector"),
        (
            json!({"command":UPDATE,"destructive":false,"touches":["default:Articles"]}),
            "additive",
        ),
    ] {
        let error = load(json!({"roles":{"admin":{"writeProcedures":[entry]}}}))
            .unwrap_err()
            .to_string();
        assert!(
            error.contains(reason) && error.contains(UPDATE) && error.contains("admin"),
            "{error}"
        );
    }
}

#[test]
fn generated_tool_names_must_be_unambiguous_and_fit_mcp() {
    for (names, reason) in [
        (
            vec![("a", "b__c".to_owned()), ("a__b", "c".to_owned())],
            "collision",
        ),
        (vec![("a", "x".repeat(120))], "128"),
        (vec![("a", "x".repeat(119))], "connector"),
    ] {
        let entries: Vec<_> = names
            .iter()
            .map(|(graph, name)| grant(&format!("{graph}:{name}")))
            .collect();
        let (mut metadata, extensions) =
            fixture(json!({"roles":{"admin":{"writeProcedures":entries}}})).unwrap();
        let procedure = procedure(&mut metadata).clone();
        for (graph, name) in names {
            let mut copy = procedure.clone();
            copy.command.name = metadata_resolve::Qualified::new(
                open_dds::identifier::SubgraphName::try_new(graph).unwrap(),
                open_dds::identifier::Identifier::new(name).unwrap().into(),
            );
            metadata.commands.insert(copy.command.name.clone(), copy);
        }
        let error = extensions.resolve(&metadata).unwrap_err().to_string();
        assert!(error.contains(reason), "{error}");
    }
}

#[test]
fn duplicate_checks_do_not_change_unrelated_opendd_objects() {
    let mut input: Value = serde_json::from_str(GRAPH).unwrap();
    input["supergraph"]["objects"].as_array_mut().unwrap().push(json!({
        "kind":"McpConfig","version":"v1","definition":{"roles":{"admin":{"writeProcedures":[]}}}
    }));
    let original = input.to_string();
    let duplicate = original.replacen(
        r#""rootOperationTypeName":"Query""#,
        r#""rootOperationTypeName":"Ignored","rootOperationTypeName":"Query""#,
        1,
    );
    assert_ne!(original, duplicate);
    mokeql_metadata::parse(&duplicate).unwrap();
}
