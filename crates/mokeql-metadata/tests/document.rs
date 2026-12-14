#[test]
fn repeated_supergraph_keeps_the_last_value() {
    mokeql_metadata::parse(r#"{"version":"v2","supergraph":null,"supergraph":{"objects":[]}}"#)
        .unwrap();
}

#[test]
fn repeated_objects_keeps_the_last_value() {
    mokeql_metadata::parse(r#"{"version":"v2","supergraph":{"objects":null,"objects":[]}}"#)
        .unwrap();
}

#[test]
fn duplicates_in_discarded_non_config_values_do_not_reject_the_document() {
    for input in [
        r#"{"version":"v2","supergraph":[{"a":1,"a":2}],"supergraph":{"objects":[]}}"#,
        r#"{"version":"v2","supergraph":{"objects":{"x":{"a":1,"a":2}},"objects":[]}}"#,
        r#"{"version":"v2","supergraph":{"objects":[[{"a":1,"a":2}]],"objects":[]}}"#,
    ] {
        mokeql_metadata::parse(input).unwrap();
    }
}

#[test]
fn duplicate_mcp_config_keys_are_rejected_regardless_of_kind_order() {
    for (object, key) in [
        (
            r#"{"kind":"McpConfig","kind":"GraphqlConfig","version":"v1","definition":{}}"#,
            "kind",
        ),
        (
            r#"{"kind":"GraphqlConfig","kind":"McpConfig","version":"v1","definition":{}}"#,
            "kind",
        ),
        (
            r#"{"definition":{},"definition":{},"version":"v1","kind":"McpConfig"}"#,
            "definition",
        ),
        (
            r#"{"definition":{"limits":{},"limits":{}},"version":"v1","kind":"McpConfig"}"#,
            "limits",
        ),
    ] {
        let input = format!(r#"{{"version":"v2","supergraph":{{"objects":[{object}]}}}}"#);
        let error = mokeql_metadata::parse(&input).unwrap_err().to_string();
        assert!(
            error.contains("duplicate") && error.contains(key),
            "{error}"
        );
    }
}
