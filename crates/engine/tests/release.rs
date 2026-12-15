//! Exercise the same command a reviewer runs, with synthetic releases.
#![cfg(unix)]
use serde_json::{Value, json};
use std::process::Command;

#[path = "entitlements/fixture.rs"]
#[allow(dead_code)]
mod fixture;
#[path = "entitlements/sources.rs"]
#[allow(dead_code)]
mod sources;

fn write(dir: &tempfile::TempDir, file: &str, value: &Value) {
    std::fs::write(dir.path().join(file), value.to_string()).unwrap();
}

fn candidate() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    write(&dir, "auth.json", &sources::auth());
    write(&dir, "metadata.json", &file_graph());
    write(
        &dir,
        "access.json",
        &json!({"sample":[{"id":"private"}],"empty":[]}),
    );
    write(
        &dir,
        "probes.json",
        &json!({
            "visibility":{"model":"default:Notes","field":"id","role":"user","sessionVariable":"x-mokeql-projects"},"narrow":{"subject":"sample","rows":[{"id":"private"}]},
            "empty":"empty","missing":"absent"
        }),
    );
    dir
}

fn run(dir: &tempfile::TempDir, args: &[&str], code: i32) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_mokeql"))
        .env_clear()
        .current_dir(dir.path())
        .arg("release")
        .args(args)
        .output()
        .expect("infrastructure failure launching CLI");
    let stdout = String::from_utf8(output.stdout).unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert_eq!(
        output
            .status
            .code()
            .expect("infrastructure failure: CLI terminated by signal"),
        code,
        "{stdout}{stderr}"
    );
    assert!(stderr.is_empty(), "{stderr}");
    assert!(!stdout.contains("private"), "{stdout}");
    stdout
}

fn validate(dir: &tempfile::TempDir, code: i32) -> String {
    run(
        dir,
        &[
            "validate",
            "metadata.json",
            "--authn-config-path",
            "auth.json",
            "--probes",
            "probes.json",
        ],
        code,
    )
}

#[test]
fn file_review_reports_the_release_and_grant_classes_only() {
    let report = validate(&candidate(), 0);
    assert!(report.starts_with("candidate sha256 "), "{report}");
    assert!(
        report.contains("file narrow=1 empty=1 missing=1"),
        "{report}"
    );
}

#[test]
fn file_review_rejects_invalid_or_unexpected_grants_even_outside_the_sample() {
    let dir = candidate();
    let mut graph = file_graph();
    graph["supergraph"]["objects"][0]["definition"]["maxEntriesPerUser"] = json!(1);
    write(&dir, "metadata.json", &graph);
    for (rows, class) in [
        (
            json!({"sample":[{"id":"private"}],"empty":[],"other":[{"id":"1"},{"id":"2"}]}),
            "oversized",
        ),
        (
            json!({"sample":[{"id":"private"}],"empty":[],"other":[{}]}),
            "malformed",
        ),
        (json!({"sample":[{"id":"other"}],"empty":[]}), "unexpected"),
        (json!({"sample":[],"empty":[]}), "empty"),
        (json!({"empty":[]}), "missing"),
        (
            json!({"sample":[{"id":"private"}],"empty":[{"id":"grant"}]}),
            "overbroad",
        ),
        (
            json!({"sample":[{"id":"private"}],"empty":[],"absent":[]}),
            "unexpected",
        ),
    ] {
        write(&dir, "access.json", &rows);
        assert!(validate(&dir, 1).contains(class), "{class}");
    }
}

#[test]
fn validate_checks_reserved_targets_and_isolates_access_journals() {
    let dir = candidate();
    let mut graph = file_graph();
    let log = dir.path().join("log");
    let checkpoint = dir.path().join("checkpoint");
    let provider = &mut graph["supergraph"]["objects"][0]["definition"];
    provider["accessAudit"] = json!({"journal":log,"checkpoint":checkpoint});
    write(&dir, "metadata.json", &graph);
    validate(&dir, 0);
    assert!(!log.exists() && !checkpoint.exists());
    graph["supergraph"]["objects"][0]["definition"]["accessAudit"]["checkpoint"] = json!(log);
    write(&dir, "metadata.json", &graph);
    assert!(validate(&dir, 1).contains("audit"));
    graph["supergraph"]["objects"][0]["definition"]["accessAudit"]["checkpoint"] =
        json!(checkpoint);
    graph["supergraph"]["objects"][0]["definition"]["mapping"][0]["sessionVariable"] =
        json!("x-mokeql-role");
    write(&dir, "metadata.json", &graph);
    assert!(validate(&dir, 1).contains("target"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn model_probes_check_exact_rows_identity_and_zero_rows_for_unknown_subjects() {
    use axum::{Json, Router, routing::post};
    let dir = candidate();
    for (rows, code, class) in [
        (
            json!([{"id":"private","userId":"sample"}]),
            0,
            "model narrow=1 empty=1 missing=1",
        ),
        (json!([{"id":1,"userId":"sample"}]), 1, "malformed"),
        (json!([{"id":"private","userId":"wrong"}]), 1, "malformed"),
        (json!([]), 1, "empty"),
        (json!([{"userId":"sample"}]), 1, "missing"),
        (
            json!([{"id":"private","userId":"sample"},{"id":"other","userId":"sample"}]),
            1,
            "overbroad",
        ),
    ] {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("infrastructure failure binding model");
        let mut graph = sources::model_input(listener.local_addr().unwrap());
        guard(&mut graph);
        write(&dir, "metadata.json", &graph);
        let app = Router::new().route(
            "/query",
            post(move |Json(request): Json<Value>| {
                let rows = rows.clone();
                async move {
                    let subject = &request["query"]["predicate"]["value"]["value"];
                    let answer = match subject.as_str() {
                        Some("sample") => rows,
                        Some("empty" | "absent") => json!([]),
                        _ => Value::Null,
                    };
                    Json(json!([{"rows":answer}]))
                }
            }),
        );
        let peer = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let report = validate(&dir, code);
        assert!(report.contains(class), "{report}");
        peer.abort();
    }
}

fn filtered(operator: &str) -> Value {
    let mut graph: Value = serde_json::from_str(include_str!(
        "execute/session_variables/json_enabled/array_session_variable/metadata.json"
    ))
    .unwrap();
    let mut schema: Value = serde_json::from_str(include_str!(
        "execute/common_metadata/postgres_connector_ndc_v01_schema.json"
    ))
    .unwrap();
    let objects = graph["subgraphs"][0]["objects"].as_array_mut().unwrap();
    let scalar = &mut objects[0]["definition"]["operand"]["scalar"];
    scalar["comparisonOperators"][1]["name"] = json!(operator);
    let connector = schema["subgraphs"][0]["objects"].as_array_mut().unwrap();
    let operators = &mut connector[0]["definition"]["schema"]["schema"]["scalar_types"]["int4"]["comparison_operators"];
    if operator == "_nin" {
        operators[operator] = json!({"type":"custom","argument_type":{"type":"array","element_type":{"type":"named","name":"int4"}}});
    }
    for object in &mut *objects {
        if object["kind"] == "ModelPermissions" {
            object["definition"]["permissions"][0]["select"]["filter"] = json!({"fieldComparison":{"field":"author_id","operator":operator,"value":{"sessionVariable":"x-mokeql-projects"}}});
        }
    }
    objects.append(connector);
    graph["supergraph"] =
        sources::graph(&json!({"file":{"path":"access.json"}}))["supergraph"].take();
    graph["supergraph"]["objects"][0]["definition"]["mapping"][0]["type"] = json!("Int");
    graph
}

#[test]
fn empty_membership_must_close_the_resolved_filter() {
    let dir = candidate();
    write(
        &dir,
        "access.json",
        &json!({"sample":[{"id":7}],"empty":[]}),
    );
    write(
        &dir,
        "probes.json",
        &json!({"visibility":{"model":"default:Authors","field":"author_id","role":"user","sessionVariable":"x-mokeql-projects"},"narrow":{"subject":"sample","rows":[{"id":7}]},"empty":"empty","missing":"absent"}),
    );
    write(&dir, "metadata.json", &filtered("_in"));
    validate(&dir, 0);
    write(&dir, "metadata.json", &filtered("_nin"));
    assert!(validate(&dir, 1).contains("overbroad"));
}

fn diff(dir: &tempfile::TempDir) -> String {
    let report = run(dir, &["diff", "base.json", "metadata.json"], 0);
    let mut lines = report.lines();
    for label in ["base sha256 ", "candidate sha256 "] {
        let digest = lines.next().unwrap().strip_prefix(label).unwrap();
        assert!(digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_hexdigit()));
    }
    format!("{}\n", lines.collect::<Vec<_>>().join("\n"))
}

#[test]
fn permission_diff_is_sorted_and_redacts_the_file_and_audit_paths() {
    let dir = candidate();
    let mut base = filtered("_in");
    base["supergraph"]["objects"][0]["definition"]["accessAudit"] =
        json!({"journal":"/private/log","checkpoint":"/private/checkpoint"});
    write(&dir, "base.json", &base);
    write(&dir, "access.json", &json!({"private":[{"id":7}]}));
    let mut next = filtered("_in");
    next["supergraph"]["objects"][0]["definition"]["mapping"][0]["sessionVariable"] =
        json!("x-mokeql-teams");
    for o in next["subgraphs"][0]["objects"].as_array_mut().unwrap() {
        if o["kind"] == "ModelPermissions" || o["kind"] == "TypePermissions" {
            let permission = &mut o["definition"]["permissions"][0];
            permission["role"] = json!("reader");
            if permission.get("select").is_some() {
                permission["select"]["filter"] = Value::Null;
            } else {
                permission["output"]["allowedFields"] = json!(["author_id"]);
            }
        }
    }
    write(&dir, "metadata.json", &next);
    assert_eq!(diff(&dir), include_str!("release/permissions.txt"));
}

#[test]
fn membership_only_diff_reports_changed_subject_counts_and_hashes_the_loaded_bytes() {
    let dir = candidate();
    let mut previous = sources::graph(&json!({"file":{"path":"old.json"}}));
    guard(&mut previous);
    write(&dir, "base.json", &previous);
    write(
        &dir,
        "old.json",
        &json!({"sample":[{"id":"old"}],"revoked":[]}),
    );
    assert_eq!(diff(&dir), include_str!("release/memberships.txt"));
    let before = validate(&dir, 0);
    std::fs::write(
        dir.path().join("access.json"),
        r#"{ "empty": [], "sample": [{"id":"private"}] }"#,
    )
    .unwrap();
    let after = validate(&dir, 0);
    assert_ne!(before, after);
    assert_eq!(diff(&dir), include_str!("release/memberships.txt"));
}

#[test]
fn offline_review_never_needs_the_api_credential() {
    let dir = candidate();
    write(&dir, "base.json", &sources::graph(&sources::api_source()));
    let next: Value = serde_json::from_str(include_str!("mokeql_names/metadata.json")).unwrap();
    write(&dir, "metadata.json", &next);
    // Removing the provider also switches off JSON session variables in
    // this fixture, changing the enforced role conditions on both models.
    assert_eq!(
        diff(&dir),
        "- mapping id String[] -> x-mokeql-projects\n- provider api\n\
         ~ model rules default:Articles (details changed)\n\
         ~ model rules default:Notes (details changed)\n"
    );
}

#[test]
fn digest_matches_independent_sha256_of_length_prefixed_paths_and_bytes() {
    let dir = candidate();
    std::fs::write(dir.path().join("metadata.json"), r#"{"version":"v2","subgraphs":[],"flags":{"json_session_variables":true},"supergraph":{"objects":[{"kind":"EntitlementProvider","version":"v1","definition":{"name":"memberships","source":{"file":{"path":"access.json"}},"key":"principal.userId","mapping":[{"field":"id","collect":true,"type":"String","sessionVariable":"x-mokeql-projects"}]}}]}}"#).unwrap();
    std::fs::write(
        dir.path().join("access.json"),
        r#"{"empty":[],"sample":[{"id":"private"}]}"#,
    )
    .unwrap();
    assert_eq!(
        run(&dir, &["diff", "metadata.json", "metadata.json"], 0)
            .lines()
            .nth(1),
        Some("candidate sha256 ba8f643b1f73010c942985ff72466aa84a290219f7e4d442ef9b6fd62e89b2b3")
    );
}

#[test]
fn offline_diff_flags_api_credential_review_without_revealing_the_reference() {
    let dir = candidate();
    let mut graph = sources::graph(&sources::api_source());
    write(&dir, "base.json", &graph);
    graph["supergraph"]["objects"][0]["definition"]["source"]["api"]["bearerToken"]["valueFromEnv"] =
        json!("MOKEQL_private");
    write(&dir, "metadata.json", &graph);
    assert!(diff(&dir).contains("credential reference"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn model_timeout_is_a_failed_probe() {
    let dir = candidate();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("infrastructure failure binding model");
    let mut graph = sources::model_input(listener.local_addr().unwrap());
    guard(&mut graph);
    graph["supergraph"]["objects"][0]["definition"]["timeoutMs"] = json!(30);
    write(&dir, "metadata.json", &graph);
    assert_eq!(validate(&dir, 1), "source timeout\n");
}

#[test]
fn conditional_field_changes_survive_redaction() {
    let dir = candidate();
    let mut graph: Value = serde_json::from_str(include_str!(
        "../../metadata-resolve/tests/passing/type_permissions/v2/rules_based/metadata.json"
    ))
    .unwrap();
    write(&dir, "base.json", &graph);
    let rule = &mut graph["subgraphs"][0]["objects"][1]["definition"]["permissions"]["rulesBased"]
        [0]["allowFields"];
    rule["condition"]["equal"]["right"]["literal"] = json!("private");
    write(&dir, "metadata.json", &graph);
    assert!(diff(&dir).contains("~ field rules subgraphs:Album"));
}

#[test]
fn removed_or_disconnected_visibility_guard_fails_even_with_correct_grants() {
    let dir = candidate();
    let mut graph = file_graph();
    for filter in [
        Value::Null,
        json!({"fieldComparison":{"field":"id","operator":"_in","value":{"sessionVariable":"x-mokeql-other"}}}),
    ] {
        guard(&mut graph);
        graph["subgraphs"][0]["objects"][6]["definition"]["permissions"][0]["select"]["filter"] =
            filter;
        write(&dir, "metadata.json", &graph);
        assert!(validate(&dir, 1).contains("visibility"));
    }
}

fn guard(graph: &mut Value) {
    let objects = &mut graph["subgraphs"][0]["objects"];
    objects[0]["definition"]["schema"]["schema"]["scalar_types"]["String"]["comparison_operators"]
        ["_in"] = json!({"type":"in"});
    objects[6]["definition"]["permissions"][0]["select"]["filter"] = json!({"fieldComparison":{"field":"id","operator":"_in","value":{"sessionVariable":"x-mokeql-projects"}}});
}

fn file_graph() -> Value {
    let mut graph = sources::graph(&json!({"file":{"path":"access.json"}}));
    guard(&mut graph);
    graph
}

#[test]
fn relational_grants_are_visible_even_when_select_does_not_change() {
    let dir = candidate();
    let mut graph: Value =
        serde_json::from_str(include_str!("mokeql_names/metadata.json")).unwrap();
    let schema = &mut graph["subgraphs"][0]["objects"][0]["definition"]["schema"];
    schema["version"] = json!("v0.2");
    schema["capabilities"]["version"] = json!("0.2.9");
    schema["schema"]["object_types"]["row"]["foreign_keys"] = json!({});
    schema["schema"]["collections"][0]["relational_mutations"] =
        json!({"insertable":true,"updatable":true,"deletable":true});
    write(&dir, "base.json", &graph);
    graph["subgraphs"][0]["objects"][6]["definition"]["permissions"][0]["relationalDelete"] =
        json!({});
    write(&dir, "metadata.json", &graph);
    assert_eq!(diff(&dir), include_str!("release/relational.txt"));
}

#[test]
fn installed_oversized_denials_do_not_prevent_review_of_their_removal() {
    let dir = candidate();
    let mut base = file_graph();
    let provider = &mut base["supergraph"]["objects"][0]["definition"];
    provider["source"]["file"]["path"] = json!("old.json");
    provider["maxEntriesPerUser"] = json!(1);
    write(&dir, "base.json", &base);
    write(
        &dir,
        "old.json",
        &json!({"sample":[{"id":"private"},{"id":"private"}]}),
    );
    assert!(diff(&dir).contains("base oversized=1"));
}

#[test]
fn compact_discovery_shows_role_exposure_even_when_tools_stay_fixed() {
    let dir = candidate();
    let mut graph: Value =
        serde_json::from_str(include_str!("../../jsonapi/tests/static/metadata.json")).unwrap();
    let settings = graph["supergraph"]["objects"].as_array_mut().unwrap();
    settings.push(json!({"kind":"McpConfig","version":"v1","definition":{
        "compactThreshold":0,"roles":{"admin":{"exposure":{"exclude":["default:Authors","default:get_article_by_id"]}}}
    }}));
    let index = settings.len() - 1;
    write(&dir, "base.json", &graph);
    graph["supergraph"]["objects"][index]["definition"]["roles"] = json!({});
    write(&dir, "metadata.json", &graph);
    assert_eq!(diff(&dir), include_str!("release/compact.txt"));
}

#[test]
fn destination_policy_changes_are_visible_offline() {
    let dir = candidate();
    let mut graph = sources::graph(&sources::api_source());
    write(&dir, "base.json", &graph);
    graph["supergraph"]["objects"][0]["definition"]["source"]["api"]["allowPrivateAddresses"] =
        json!(true);
    write(&dir, "metadata.json", &graph);
    assert!(diff(&dir).contains("~ provider api (details changed)"));
    graph["supergraph"]["objects"][0]["definition"]["source"]["api"]["url"] =
        json!("https://127.0.0.1/private");
    write(&dir, "metadata.json", &graph);
    assert_eq!(
        run(&dir, &["diff", "base.json", "metadata.json"], 1),
        "metadata malformed\n"
    );
}

#[test]
fn enforced_rules_survive_duplicate_roles_with_identical_last_entries() {
    let dir = candidate();
    let mut graph = file_graph();
    write(&dir, "base.json", &graph);
    let permissions = graph["subgraphs"][0]["objects"][6]["definition"]["permissions"]
        .as_array_mut()
        .unwrap();
    permissions.insert(0, json!({"role":"user","select":{"filter":null}}));
    write(&dir, "metadata.json", &graph);
    assert!(diff(&dir).contains("~ model rules default:Notes (details changed)"));
}

#[test]
fn command_grants_are_visible_in_the_diff() {
    let dir = candidate();
    let mut graph: Value =
        serde_json::from_str(include_str!("../../jsonapi/tests/static/metadata.json")).unwrap();
    write(&dir, "base.json", &graph);
    let permission = graph["subgraphs"][0]["objects"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|o| {
            o["kind"] == "CommandPermissions"
                && o["definition"]["commandName"] == "get_article_by_id"
        })
        .unwrap();
    permission["definition"]["permissions"][0]["allowExecution"] = json!(false);
    write(&dir, "metadata.json", &graph);
    let report = diff(&dir);
    assert!(report.contains("- command admin default:get_article_by_id\n"));
    assert!(report.contains("~ command rules default:get_article_by_id (details changed)"));
}

#[test]
fn tool_and_source_changes_keep_private_details_out_of_the_diff() {
    let dir = candidate();
    let mut graph = file_graph();
    write(&dir, "base.json", &graph);
    let objects = &mut graph["subgraphs"][0]["objects"];
    objects[3]["definition"]["description"] = json!("private");
    objects[0]["definition"]["url"]["singleUrl"]["value"] = json!("https://private.invalid");
    write(&dir, "metadata.json", &graph);
    let report = diff(&dir);
    assert!(
        report.contains("~ tool user query_notes (details changed)"),
        "{report}"
    );
    assert!(
        report.contains("~ source default:Notes (details changed)"),
        "{report}"
    );
}

#[test]
fn scalar_mapping_fails_before_live_probes() {
    let dir = candidate();
    let mut graph = sources::graph(&sources::api_source());
    guard(&mut graph);
    graph["supergraph"]["objects"][0]["definition"]["mapping"].as_array_mut().unwrap().push(
        json!({"field":"id","type":"String","collect":false,"sessionVariable":"x-mokeql-account"}));
    write(&dir, "metadata.json", &graph);
    assert_eq!(
        validate(&dir, 1),
        "empty probe requires collection mappings\n"
    );
}

#[test]
fn referenced_grants_must_stay_inside_the_release() {
    let dir = candidate();
    let other = candidate();
    let path = dir.path().join("access.json");
    std::fs::remove_file(&path).unwrap();
    std::os::unix::fs::symlink(other.path().join("access.json"), path).unwrap();
    assert_eq!(validate(&dir, 1), "file unreadable\n");
}

#[test]
fn membership_uses_the_resolved_kind_even_for_misleading_operator_names() {
    let dir = candidate();
    let mut graph = file_graph();
    let objects = &mut graph["subgraphs"][0]["objects"];
    objects[0]["definition"]["schema"]["schema"]["scalar_types"]["String"]["comparison_operators"] = json!({"member":{"type":"in"},"_in":{"type":"custom","argument_type":{"type":"array","element_type":{"type":"named","name":"String"}}}});
    write(&dir, "metadata.json", &graph);
    assert_eq!(validate(&dir, 1), "filter overbroad\n");
    graph["subgraphs"][0]["objects"][6]["definition"]["permissions"][0]["select"]["filter"]["fieldComparison"]
        ["operator"] = json!("member");
    write(&dir, "metadata.json", &graph);
    validate(&dir, 0);
}
