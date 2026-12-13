use metadata_resolve::configuration::Configuration;
use mokeql_metadata::{Resolved, parse};
use serde_json::{Value, json};

fn fixture() -> Value {
    serde_json::from_str(include_str!(
        "../../engine/tests/mokeql_names/metadata.json"
    ))
    .unwrap()
}

fn object<'a>(input: &'a mut Value, kind: &str, name: &str) -> &'a mut Value {
    let key = match kind {
        "ModelPermissions" => "modelName",
        "TypePermissions" => "typeName",
        _ => "name",
    };
    input["subgraphs"][0]["objects"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|obj| obj["kind"] == kind && obj["definition"][key] == name)
        .unwrap()
}

fn permission<'a>(object: &'a mut Value, role: &str) -> &'a mut Value {
    object["definition"]["permissions"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|p| p["role"] == role)
        .unwrap()
}

fn policy() -> Value {
    json!({"kind":"CachePolicy","version":"v1","definition":{
        "target":{"model":"Notes"}, "ttl":"30s", "mode":"always"
    }})
}

fn load(mut input: Value, objects: Vec<Value>) -> anyhow::Result<Resolved> {
    input["subgraphs"][0]["objects"]
        .as_array_mut()
        .unwrap()
        .extend(objects);
    let (metadata, extensions) = parse(&input.to_string())?;
    let (metadata, _) = metadata_resolve::resolve(metadata, &Configuration::default())
        .map_err(|errors| anyhow::anyhow!("{errors:?}"))?;
    extensions.resolve(&metadata)
}

#[test]
fn loads_a_policy_alongside_the_other_kinds() {
    let mut input = fixture();
    input["supergraph"] = json!({"objects":[
        {"kind":"McpConfig","version":"v1","definition":{"compactThreshold":7}}
    ]});
    let settings = load(input, vec![
        json!({"kind":"AgentContext","version":"v1","definition":{"target":{"model":"Notes"},"summary":"One note"}}),
        json!({"kind":"Glossary","version":"v1","definition":{"name":"notes","terms":[{"term":"Note","definition":"A record"}]}}),
        json!({"kind":"AgentPrompt","version":"v1","definition":{"name":"list_notes","description":"List notes","template":"List notes","permissions":{"roles":["user"]}}}),
        policy(),
    ]).unwrap();
    assert_eq!(settings.defaults.compact_threshold, 7);
    assert_eq!(settings.cache_policies.len(), 1);
}

#[test]
fn only_the_target_gets_a_local_always_policy_with_safe_defaults() {
    assert!(load(fixture(), vec![]).unwrap().cache_policies.is_empty());
    let settings = load(fixture(), vec![policy()]).unwrap();
    assert_eq!(settings.cache_policies.len(), 1);
    let (target, policy) = settings.cache_policies.first_key_value().unwrap();
    assert_eq!(target.subgraph.to_string(), "default");
    assert_eq!(target.name.to_string(), "Notes");
    assert_eq!(policy.ttl, std::time::Duration::from_secs(30));
    assert_eq!(policy.ttl_jitter_percent, 0);
    assert_eq!(policy.max_entry_bytes, 1_000_000);
    assert!(policy.coalesce);
    assert!(policy.key_by.headers.is_empty());
}

fn rejected(input: Value, objects: Vec<Value>, field: &str, message: &str) {
    let error = load(input, objects).unwrap_err().to_string();
    assert!(
        error.contains("CachePolicy at $.subgraphs[0].objects[")
            && error.contains(&format!("].definition.{field}"))
            && error.contains(message),
        "{error}"
    );
}

#[test]
fn targets_must_be_unique_models_in_the_declaring_subgraph() {
    for (target, field, reason) in [
        (json!({"command":"Notes"}), "target.command", "command"),
        (json!({"model":"Missing"}), "target.model", "Missing"),
        (json!({"model":"Notes","extra":true}), "target", "extra"),
    ] {
        let mut item = policy();
        item["definition"]["target"] = target;
        rejected(fixture(), vec![item], field, reason);
    }
    rejected(
        fixture(),
        vec![policy(), policy()],
        "target.model",
        "duplicate",
    );
}

#[test]
fn checks_explicit_mode_and_the_bounds_of_local_policies() {
    let mut item = policy();
    let fields = &mut item["definition"];
    fields["store"] = json!("local");
    fields["ttlJitter"] = json!("50%");
    fields["maxEntryBytes"] = json!("2MB");
    fields["coalesce"] = json!(false);
    let settings = load(fixture(), vec![item]).unwrap();
    let policy_info = settings.cache_policies.values().next().unwrap();
    assert_eq!(policy_info.ttl_jitter_percent, 50);
    assert_eq!(policy_info.max_entry_bytes, 2_000_000);
    assert!(!policy_info.coalesce);

    for field in ["ttl", "mode"] {
        let mut item = policy();
        item["definition"].as_object_mut().unwrap().remove(field);
        rejected(fixture(), vec![item], field, "required");
    }
    for (field, value) in [
        ("staleWhileRevalidate", json!("60s")),
        ("directive", json!({})),
        ("directive", Value::Null),
        ("mode", json!("onDirective")),
        ("store", json!("layered")),
    ] {
        let mut item = policy();
        item["definition"][field] = value;
        rejected(fixture(), vec![item], field, "not supported in v1");
    }
    for (field, value) in [
        ("ttl", json!("0s")),
        ("ttl", json!("4294967296s")),
        ("ttl", json!(1)),
        ("ttlJitter", json!("51%")),
        ("ttlJitter", json!("-1%")),
        ("ttlJitter", json!(10)),
        ("maxEntryBytes", json!(0)),
        ("maxEntryBytes", json!(16_000_001)),
        ("maxEntryBytes", json!("4294967295MB")),
        ("coalesce", Value::Null),
        ("mode", json!("sometimes")),
        ("store", Value::Null),
        ("cache", json!({})),
    ] {
        let mut item = policy();
        item["definition"][field] = value;
        rejected(fixture(), vec![item], field, field);
    }
}

#[test]
fn key_by_never_disables_role_or_the_full_session() {
    let mut item = policy();
    for key in [
        json!({"role":true,"sessionVariables":"all","headers":["X-Mokeql-Tenant"]}),
        json!({"sessionVariables":["x-mokeql-id"],"headers":["x-mokeql-tenant"]}),
    ] {
        item["definition"]["keyBy"] = key;
        let settings = load(fixture(), vec![item.clone()]).unwrap();
        let policy = settings.cache_policies.values().next().unwrap();
        assert_eq!(policy.key_by.headers, ["x-mokeql-tenant".to_owned()].into());
    }
    for (key, field) in [
        (json!({"role":false}), "keyBy.role"),
        (json!({"role":null}), "keyBy.role"),
        (json!({"sessionVariables":"none"}), "keyBy.sessionVariables"),
        (
            json!({"sessionVariables":["tenant"]}),
            "keyBy.sessionVariables[0]",
        ),
        (json!({"headers":["bad header"]}), "keyBy.headers[0]"),
        (json!({"headers":null}), "keyBy.headers"),
        (json!({"extra":true}), "keyBy.extra"),
        (json!([]), "keyBy"),
    ] {
        item["definition"]["keyBy"] = key;
        rejected(fixture(), vec![item.clone()], field, field);
    }
}

#[test]
fn explicit_lists_cover_every_role_including_filters_and_field_presets() {
    let mut input = fixture();
    let connector = &mut object(&mut input, "DataConnectorLink", "db")["definition"];
    connector["schema"]["schema"]["scalar_types"]["String"]["comparison_operators"] =
        json!({"_eq":{"type":"equal"}});
    let editor = permission(object(&mut input, "ModelPermissions", "Notes"), "editor");
    editor["select"]["filter"] = json!({"not":{"or":[{"and":[
        {"fieldComparison":{"field":"id","operator":"_eq","value":{"sessionVariable":"x-mokeql-owner"}}}
    ]}]}});
    let user = permission(object(&mut input, "TypePermissions", "Row"), "user");
    user["input"] = json!({"fieldPresets":[
        {"field":"id","value":{"sessionVariable":"x-mokeql-tenant"}}
    ]});
    load(input.clone(), vec![policy()]).unwrap();
    let mut item = policy();
    for (present, missing) in [
        ("x-mokeql-tenant", "x-mokeql-owner"),
        ("x-mokeql-owner", "x-mokeql-tenant"),
    ] {
        item["definition"]["keyBy"] = json!({"sessionVariables":[present]});
        rejected(
            input.clone(),
            vec![item.clone()],
            "keyBy.sessionVariables",
            missing,
        );
    }
    item["definition"]["keyBy"] = json!({"sessionVariables":["X-Mokeql-Owner","x-mokeql-tenant"]});
    load(input, vec![item]).unwrap();
}

#[test]
fn every_forwarded_header_must_be_keyed_even_with_default_key_by() {
    let mut input = fixture();
    let connector = &mut object(&mut input, "DataConnectorLink", "db")["definition"];
    connector["schema"]["schema"]["scalar_types"]["Headers"] = json!({
        "representation":{"type":"json"},"aggregate_functions":{},"comparison_operators":{}
    });
    connector["schema"]["schema"]["collections"][0]["arguments"]["headers"] =
        json!({"type":{"type":"named","name":"Headers"}});
    connector["argumentPresets"] = json!([{"argument":"headers","value":{"httpHeaders":{
        "forward":["X-Mokeql-Tenant","Accept-Language"],
        "additional":{"x-mokeql-id":{"sessionVariable":"x-mokeql-user-id"}}
    }}}]);
    let mut item = policy();
    rejected(
        input.clone(),
        vec![item.clone()],
        "keyBy.headers",
        "x-mokeql-tenant",
    );
    item["definition"]["keyBy"] = json!({"headers":["x-mokeql-tenant"]});
    rejected(
        input.clone(),
        vec![item.clone()],
        "keyBy.headers",
        "accept-language",
    );
    item["definition"]["keyBy"]["headers"] = json!(["x-mokeql-tenant", "ACCEPT-LANGUAGE"]);
    load(input.clone(), vec![item.clone()]).unwrap();
    item["definition"]["keyBy"]["sessionVariables"] = json!([]);
    rejected(
        input.clone(),
        vec![item.clone()],
        "keyBy.sessionVariables",
        "x-mokeql-user-id",
    );
    item["definition"]["keyBy"]["sessionVariables"] = json!(["x-mokeql-user-id"]);
    load(input, vec![item]).unwrap();
}

fn plugin(stage: &str, request: &Value) -> Value {
    let mut hook = json!({"kind":"LifecyclePluginHook","version":"v1","definition":{
        "pre":stage,"name":"cache","url":{"value":"http://localhost:1234"},
        "config":{"request":request}
    }});
    if stage == "ndcRequest" {
        hook["definition"]["connectors"] = json!(["db"]);
    }
    hook
}

#[test]
fn connector_hook_forwarding_is_checked_too() {
    let hook = plugin("ndcRequest", &json!({"forwardHeaders":["X-Mokeql-Site"]}));
    rejected(
        fixture(),
        vec![hook.clone(), policy()],
        "keyBy.headers",
        "x-mokeql-site",
    );
    let mut item = policy();
    item["definition"]["keyBy"] = json!({"headers":["x-mokeql-site"]});
    load(fixture(), vec![item, hook]).unwrap();
}

// The loader reports build warnings on stderr, just like OpenDD startup.
#[test]
fn warns_only_when_a_policy_and_a_possible_caching_hook_coexist() {
    const CASE: &str = "MOKEQL_TEST_CACHE_HOOK";
    if let Ok(stage) = std::env::var(CASE) {
        let hook = plugin(&stage, &json!({"rawRequest":{"query":{}}}));
        load(fixture(), vec![hook.clone()]).unwrap();
        load(fixture(), vec![policy()]).unwrap();
        load(fixture(), vec![hook, policy()]).unwrap();
        return;
    }
    for stage in ["parse", "response"] {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "warns_only_when_a_policy_and_a_possible_caching_hook_coexist",
                "--nocapture",
            ])
            .env(CASE, stage)
            .output()
            .unwrap();
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(output.status.success(), "{stderr}");
        assert_eq!(
            stderr.matches("Warning: CachePolicy").count(),
            1,
            "{stderr}"
        );
    }
}

#[test]
fn permission_conditions_and_boolean_argument_presets_count() {
    let mut item = policy();
    item["definition"]["keyBy"] = json!({"sessionVariables":[]});
    let mut input = fixture();
    let permissions = object(&mut input, "TypePermissions", "Row");
    permissions["version"] = json!("v2");
    permissions["definition"]["permissions"] = json!({"rulesBased":[{"allowFields":{
        "condition":{"equal":{"left":{"literal":"yes"},"right":{"sessionVariable":"x-mokeql-visible"}}},
        "fields":["id"]
    }}]});
    rejected(
        input.clone(),
        vec![item.clone()],
        "keyBy.sessionVariables",
        "x-mokeql-visible",
    );
    item["definition"]["keyBy"]["sessionVariables"] = json!(["x-mokeql-visible"]);
    load(input, vec![item.clone()]).unwrap();

    let input: Value = serde_json::from_str(include_str!("../../metadata-resolve/tests/passing/model_permissions/predicate_args_can_be_preset/metadata.json")).unwrap();
    item["definition"]["target"]["model"] = json!("Albums");
    rejected(
        input.clone(),
        vec![item.clone()],
        "keyBy.sessionVariables",
        "x-mokeql-album-id",
    );
    item["definition"]["keyBy"]["sessionVariables"] = json!(["x-mokeql-album-id"]);
    load(input, vec![item]).unwrap();
}

#[test]
fn policies_leave_opendd_bytes_and_sibling_errors_unchanged() {
    let resolve_bytes = |input: &Value| {
        let (raw, extensions) = parse(&input.to_string()).unwrap();
        let (metadata, _) = metadata_resolve::resolve(raw, &Configuration::default()).unwrap();
        extensions.resolve(&metadata).unwrap();
        let mut bytes = Vec::new();
        ciborium::into_writer(&metadata, &mut bytes).unwrap();
        bytes
    };
    let mut input = fixture();
    let original = resolve_bytes(&input);
    input["subgraphs"][0]["objects"]
        .as_array_mut()
        .unwrap()
        .insert(0, policy());
    assert!(resolve_bytes(&input) == original);
    let invalid = json!({"kind":"UnknownSibling","version":"v1","definition":{}});
    let alone = load(fixture(), vec![invalid.clone()])
        .unwrap_err()
        .to_string();
    assert!(alone.contains("UnknownSibling"));
    assert_eq!(load(input, vec![invalid]).unwrap_err().to_string(), alone);
}

#[test]
fn a_model_in_another_subgraph_cannot_satisfy_a_target() {
    let mut input = fixture();
    input["subgraphs"]
        .as_array_mut()
        .unwrap()
        .push(json!({"name":"other","objects":[policy()]}));
    let err = load(input, vec![]).unwrap_err().to_string();
    assert!(
        err.contains("CachePolicy at $.subgraphs[1].objects[0].definition.target.model")
            && err.contains("Notes"),
        "{err}"
    );
}
