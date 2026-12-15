use super::super::authn::entitlements::{Principal, TokenMarker};
use super::super::{FileSource, audit::Audited, cache::Cache};
use super::*;
use crate::write_journal::access::preview::{Operation, Request};
use open_dds::permissions::Role;
use serde_json::{Value, json};
use tempfile::NamedTempFile;

fn identity(name: &str) -> VerifiedIdentity {
    VerifiedIdentity {
        principal: Principal::from_verified("issuer", name).unwrap(),
        tenant: "north".into(),
        role: Role::new("analyst"),
        scopes: vec!["reports:read".into()],
        user_id: "trusted-user-variable".into(),
    }
}

fn lines(log: &NamedTempFile) -> Vec<Value> {
    std::fs::read_to_string(log.path())
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

#[tokio::test]
async fn both_target_decisions_are_exclusive_to_preview_even_when_access_audit_is_on() {
    let [access, checks, preview, checkpoint] =
        std::array::from_fn(|_| NamedTempFile::new().unwrap());
    let provider: Provider = serde_json::from_value(json!({
        "name":"directory", "key":"principal.userId", "source":{"file":{"path":"grants"}},
        "mapping":[{"field":"id","type":"Int","collect":true,"sessionVariable":"x-mokeql-projects"}],
        "accessAudit":{"journal":access.path(),"checkpoint":checks.path()}
    })).unwrap();
    let source = || FileSource {
        issuer: "issuer".into(),
        users: FileSource::index(
            br#"{"operator":[{"id":1}],"reader":[{"id":1}]}"#,
            &provider.mapping,
            super::super::limits(&provider),
        )
        .unwrap(),
    };
    let ordinary = Audited::new(
        Cache::new(Box::new(source()), "file", &provider),
        provider.access_audit.as_ref().unwrap(),
    )
    .unwrap();
    let targets = Target::new(source(), &provider, 4).unwrap();
    let journal = Journal::open(preview.path(), checkpoint.path()).unwrap();
    let operator = identity("operator");
    for name in ["reader", "missing"] {
        let request = Request {
            operator: &operator.principal,
            role: "reviewer",
            target: name,
            grant_id: "reviewed-1",
            grant_digest: [3; 32],
            release_digest: [4; 32],
            metadata_version: 4,
            operation: Operation::GraphqlQuery,
        };
        let result = targets
            .run(
                &journal,
                request,
                || async {
                    assert_eq!(lines(&preview).last().unwrap()["phase"], "intent");
                    ordinary
                        .resolve(Lookup {
                            principal: &operator.principal,
                            marker: Some(TokenMarker::Jwt([5; 32])),
                            metadata_version: 4,
                        })
                        .await
                        .map_err(|_| Stop::Denied(Reason::Operator))?;
                    Ok((identity("operator"), identity(name)))
                },
                |_, values| {
                    assert_eq!(values.values().next(), Some(&json!([1])));
                    assert_eq!(lines(&preview).last().unwrap()["phase"], "target_lookup");
                    (
                        vec![
                            "sales:Orders".into(),
                            "auth:Teams".into(),
                            "sales:Orders".into(),
                        ],
                        Ok(|| async {
                            assert_eq!(lines(&preview).last().unwrap()["phase"], "models");
                            Ok("private reply")
                        }),
                    )
                },
            )
            .await;
        assert_eq!(result.ok(), (name == "reader").then_some("private reply"));
    }
    let ordinary_lines = lines(&access);
    assert_eq!(ordinary_lines.len(), 2);
    assert!(
        ordinary_lines
            .iter()
            .all(|r| r["principal"]["subject"] == "operator")
    );
    let audit = lines(&preview);
    assert_eq!(
        audit
            .iter()
            .map(|r| r["phase"].as_str().unwrap())
            .collect::<Vec<_>>(),
        [
            "intent",
            "verified",
            "target_lookup",
            "models",
            "outcome",
            "intent",
            "verified",
            "target_lookup",
            "outcome"
        ]
    );
    assert_eq!(audit[2]["outcome"], "fill");
    assert_eq!(audit[7]["outcome"], "denied");
    assert_eq!(audit[8]["outcome"], "denied");
    assert_eq!(audit[8]["reason"], "source");
    let success = &audit[4];
    assert_eq!(success["outcome"], "success");
    assert_eq!(success["models"], json!(["auth:Teams", "sales:Orders"]));
    assert_eq!(success["operator_role"], "reviewer");
    assert_eq!(success["target_role"], "analyst");
    assert_eq!(
        success["target"],
        json!({"issuer":"issuer","subject":"reader"})
    );
    assert_eq!(success["grant_id"], "reviewed-1");
    assert_eq!(success["grant_digest"], json!(vec![3u8; 32]));
    assert_eq!(success["release_digest"], json!(vec![4u8; 32]));
    assert_eq!(success["metadata_version"], 4);
    assert!(
        audit[..5]
            .iter()
            .all(|v| v["attempt"] == success["attempt"])
    );
    assert_ne!(audit[5]["attempt"], success["attempt"]);
    assert!(
        !serde_json::to_string(&audit)
            .unwrap()
            .contains("private reply")
    );
}
