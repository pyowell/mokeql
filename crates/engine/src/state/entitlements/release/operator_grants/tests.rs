use super::super::Args;
use super::{Frontend, Principal, runtime::OperatorGrants};
use clap::Parser as _;
use std::fs;

const EMPTY: &str = r#"{"version":"v1","grants":[]}"#;
const ONE: &str = r#"{"version":"v1","grants":[{
    "id":"g-1","operator":{"issuer":"directory","subject":"support"},
    "frontend":"graphql","tenant":"north","targets":["café","reader"],
    "expiresAtMs":4102444800000,"ticket":"OPS-42"
}]}"#;

async fn diff(base: &str, candidate: &str) -> Result<String, &'static str> {
    let dir = tempfile::tempdir().unwrap();
    let before = dir.path().join("grants.json");
    let after = dir.path().join("next.json");
    fs::write(&before, base).unwrap();
    fs::write(&after, candidate).unwrap();
    Args::try_parse_from([
        "release",
        "grant-diff",
        before.to_str().unwrap(),
        after.to_str().unwrap(),
    ])
    .unwrap()
    .run()
    .await
}

#[tokio::test]
async fn offline_review_binds_exact_bytes_and_shows_only_counts() {
    let report = diff(EMPTY, ONE).await.unwrap();
    let mut lines = report.lines();
    assert_eq!(
        lines.next(),
        Some("base sha256 82c34181a2138a04d3d34342c12a50d17542938aeae7d221ab7a00087e4b3e3c")
    );
    let digest = lines
        .next()
        .unwrap()
        .strip_prefix("candidate sha256 ")
        .unwrap();
    assert_eq!(digest.len(), 64);
    assert!(digest.bytes().all(|b| b.is_ascii_hexdigit()));
    assert_eq!(
        lines.next(),
        Some("~ grants added=1 removed=0 targets added=2 removed=0")
    );
    assert_eq!(lines.next(), None);
}

#[tokio::test]
async fn only_strict_v1_objects_with_exact_nonempty_targets_pass_review() {
    for bad in [
        ONE.replace("v1", "v2"),
        ONE.replace("\"version\":", "\"version\":\"v1\",\"version\":"),
        ONE.replace("\"grants\":", "\"extra\":true,\"grants\":"),
        ONE.replace("\"subject\":", r#""\u0073ubject":"other","subject":"#),
        ONE.replace("\"id\":", "\"id\":\"other\",\"id\":"),
        ONE.replace("\"issuer\":", "\"other\":false,\"issuer\":"),
        ONE.replace("\"operator\":", "\"approved\":true,\"operator\":"),
        ONE.replace(
            r#"{"issuer":"directory","subject":"support"}"#,
            r#"["directory","support"]"#,
        ),
        ONE.replace("graphql", "http"),
        ONE.replace("directory", "directory*"),
        ONE.replace("north", " "),
        ONE.replace("support", "support "),
        ONE.replace("OPS-42", ""),
        ONE.replace(r#","ticket":"OPS-42""#, ""),
        ONE.replace(r#""expiresAtMs":4102444800000,"#, ""),
        ONE.replace("4102444800000", "1"),
        ONE.replace(r#""café","reader""#, ""),
        format!("{ONE} null"),
        format!("{ONE}{}", " ".repeat(65_536)),
    ] {
        assert!(matches!(
            diff(EMPTY, &bad).await,
            Err("grants invalid" | "grants oversized")
        ));
    }
    for target in [
        "", " ", "reader ", "*", "read*", "t?", "user[1]", "^abc$", "café", "support",
    ] {
        assert_eq!(
            diff(EMPTY, &ONE.replace("reader", target)).await,
            Err("grants invalid")
        );
    }
    let expired = ONE.replace("4102444800000", "1");
    assert!(
        diff(&expired, EMPTY)
            .await
            .unwrap()
            .ends_with("grants added=0 removed=1 targets added=0 removed=2")
    );
}

#[tokio::test]
async fn ids_are_immutable_and_a_request_cannot_match_two_grants() {
    let one: serde_json::Value = serde_json::from_str(ONE).unwrap();
    let grant = &one["grants"][0];
    let pair = |other: &serde_json::Value| {
        serde_json::json!({"version":"v1","grants":[grant,other]}).to_string()
    };
    let mut other = grant.clone();
    other["targets"] = serde_json::json!(["third"]);
    assert_eq!(diff(EMPTY, &pair(&other)).await, Err("grants invalid"));
    other["id"] = serde_json::json!("g-2");
    assert!(diff(ONE, &pair(&other)).await.is_ok());
    other["targets"] = serde_json::json!(["third", "reader"]);
    assert_eq!(diff(EMPTY, &pair(&other)).await, Err("grants invalid"));
    other["tenant"] = serde_json::json!("south");
    assert_eq!(diff(EMPTY, &pair(&other)).await, Err("grants invalid"));
    other["frontend"] = serde_json::json!("mcp");
    assert_eq!(diff(EMPTY, &pair(&other)).await, Err("grants invalid"));
    other["tenant"] = serde_json::json!("north");
    assert!(diff(EMPTY, &pair(&other)).await.is_ok());
    other["operator"]["issuer"] = serde_json::json!("directory/");
    assert_eq!(diff(EMPTY, &pair(&other)).await, Err("grants invalid"));
    assert_eq!(
        diff(ONE, &ONE.replace("OPS-42", "OPS-43")).await,
        Err("grant ID reused")
    );
}

fn principal(issuer: &str, subject: &str) -> Principal {
    Principal::from_verified(issuer, subject).unwrap()
}

fn candidate_digest(report: &str) -> &str {
    report
        .lines()
        .find_map(|line| line.strip_prefix("candidate sha256 "))
        .unwrap()
}

async fn approved(dir: &std::path::Path, input: &str) -> (std::path::PathBuf, std::path::PathBuf) {
    let path = dir.join("next.json");
    let pin = dir.join("approved");
    fs::write(&path, input).unwrap();
    let report = diff(EMPTY, input).await.unwrap();
    let digest = candidate_digest(&report);
    fs::write(&pin, format!("{digest}\n")).unwrap();
    (path, pin)
}

#[tokio::test]
async fn only_independently_reviewed_bytes_authorize_an_exact_attempt() {
    let dir = tempfile::tempdir().unwrap();
    let (path, pin) = approved(dir.path(), ONE).await;
    let operator = principal("directory", "support");
    let reviewer = principal("directory", "reviewer");
    let mut grants = OperatorGrants::new("directory", "north").unwrap();
    let attempt = |grants: &OperatorGrants| grants.begin(&operator, Frontend::Graphql, "café");
    assert!(attempt(&grants).is_err());
    assert!(grants.reload(&path, &pin, &operator).is_err());
    assert!(attempt(&grants).is_err());
    grants.reload(&path, &pin, &reviewer).unwrap();
    let allowed = attempt(&grants).unwrap();
    let evidence = allowed.evidence();
    assert_eq!(evidence.id, "g-1");
    assert_eq!(
        evidence.digest,
        fs::read_to_string(&pin).unwrap().trim_end()
    );
    assert_eq!(evidence.tenant, "north");
    assert_eq!(evidence.ticket, "OPS-42");
    assert_eq!(evidence.expires_at_ms, 4102444800000);
    for (who, frontend, target) in [
        (principal("Directory", "support"), Frontend::Graphql, "café"),
        (principal("directory", "Support"), Frontend::Graphql, "café"),
        (operator.clone(), Frontend::Mcp, "café"),
        (operator.clone(), Frontend::Graphql, "cafe\u{301}"),
        (operator.clone(), Frontend::Graphql, "other"),
    ] {
        assert!(grants.begin(&who, frontend, target).is_err());
    }
    assert!(OperatorGrants::new("directory", "").is_err());
    assert!(
        OperatorGrants::new("directory", "south")
            .unwrap()
            .reload(&path, &pin, &reviewer)
            .is_err()
    );
    fs::write(&path, format!("{ONE} ")).unwrap();
    assert_eq!(grants.reload(&path, &pin, &reviewer), Err("grant approval"));
    assert!(attempt(&grants).is_err());
    fs::remove_file(&pin).unwrap();
    assert!(grants.reload(&path, &pin, &reviewer).is_err());
    assert!(attempt(&grants).is_err());
}

#[tokio::test(start_paused = true)]
async fn revocation_wakes_pending_work_and_fences_dispatch_and_release_even_after_regrant() {
    let dir = tempfile::tempdir().unwrap();
    let (path, pin) = approved(dir.path(), ONE).await;
    let reviewer = principal("directory", "reviewer");
    let operator = principal("directory", "support");
    let mut grants = OperatorGrants::new("directory", "north").unwrap();
    grants.reload(&path, &pin, &reviewer).unwrap();
    let begin = |grants: &OperatorGrants| grants.begin(&operator, Frontend::Graphql, "reader");
    let waiting = begin(&grants).unwrap();
    let dispatched = begin(&grants).unwrap();
    let mut calls = 0;
    dispatched.dispatch(|| calls += 1).unwrap();
    let (tx, rx) = tokio::sync::oneshot::channel();
    let task = tokio::spawn(async move {
        tx.send(()).unwrap();
        waiting.cancelled().await;
        waiting.dispatch(|| panic!("late dispatch"))
    });
    rx.await.unwrap();
    assert!(!task.is_finished());
    approved(dir.path(), EMPTY).await;
    grants.reload(&path, &pin, &reviewer).unwrap();
    assert!(begin(&grants).is_err());
    assert_eq!(
        tokio::time::timeout(std::time::Duration::from_secs(1), task)
            .await
            .unwrap()
            .unwrap(),
        Err("preview denied")
    );
    approved(dir.path(), ONE).await;
    grants.reload(&path, &pin, &reviewer).unwrap();
    assert_eq!(
        dispatched.release(|| panic!("late result")),
        Err("preview denied")
    );
    begin(&grants).unwrap().release(|| calls += 1).unwrap();
    assert_eq!(calls, 2);

    let pending = begin(&grants).unwrap();
    fs::write(&pin, "unreviewed").unwrap();
    assert!(grants.reload(&path, &pin, &reviewer).is_err());
    assert!(pending.release(|| panic!("failed replacement")).is_err());
}

#[tokio::test(start_paused = true)]
async fn grant_expiry_stops_new_and_pending_attempts() {
    use std::time::Duration;
    let dir = tempfile::tempdir().unwrap();
    let expires = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis()
        + 60_000;
    let (path, pin) = approved(
        dir.path(),
        &ONE.replace("4102444800000", &expires.to_string()),
    )
    .await;
    let mut grants = OperatorGrants::new("directory", "north").unwrap();
    grants
        .reload(&path, &pin, &principal("directory", "reviewer"))
        .unwrap();
    let operator = principal("directory", "support");
    let begin = || grants.begin(&operator, Frontend::Graphql, "reader");
    let pending = begin().unwrap();
    tokio::time::advance(Duration::from_secs(61)).await;
    assert!(begin().is_err());
    tokio::time::timeout(Duration::from_secs(1), pending.cancelled())
        .await
        .unwrap();
    assert!(pending.release(|| panic!("expired result")).is_err());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn approved_metadata_rollback_cannot_restore_a_revoked_operator_grant() {
    use super::super::{EngineState, Publication, tests::review_files};
    use serde_json::json;

    let release = tempfile::tempdir().unwrap();
    let (metadata, auth, probes) =
        review_files(release.path(), &json!({"file":{"path":"access.json"}}));
    let file = release.path().join("access.json");
    let prior = r#"{"sample":[{"id":"private"}],"empty":[]}"#;
    fs::write(&file, prior).unwrap();
    let report = Args::Validate {
        metadata: metadata.clone(),
        authn_config_path: auth.clone(),
        probes: probes.clone(),
    }
    .run()
    .await
    .unwrap();
    let approval = release.path().join("approved");
    fs::write(&approval, candidate_digest(&report)).unwrap();
    let restore = || {
        EngineState::from_metadata_at(
            &fs::read_to_string(&metadata).unwrap(),
            Publication::new(&metadata, Some(&approval)).rollback(&probes),
            &fs::read_to_string(&auth).unwrap(),
            &metadata_resolve::configuration::Configuration::default(),
            engine_types::ExposeInternalErrors::Censor,
            mokeql_brand::AUTH_MODE_HEADER.into(),
            1_000_000,
            true,
        )
    };

    let dir = tempfile::tempdir().unwrap();
    let (path, pin) = approved(dir.path(), ONE).await;
    let reviewer = principal("directory", "reviewer");
    let operator = principal("directory", "support");
    let mut grants = OperatorGrants::new("directory", "north").unwrap();
    grants.reload(&path, &pin, &reviewer).unwrap();
    let begin = |grants: &OperatorGrants| grants.begin(&operator, Frontend::Graphql, "reader");
    let pending = begin(&grants).unwrap();
    fs::write(&file, "{}").unwrap();
    approved(dir.path(), EMPTY).await;
    grants.reload(&path, &pin, &reviewer).unwrap();
    assert!(restore().is_err());
    fs::write(&file, prior).unwrap();
    let _restored = restore().unwrap();
    assert!(begin(&grants).is_err());
    assert!(
        pending
            .release(|| panic!("rollback revived preview"))
            .is_err()
    );

    let mut restarted = OperatorGrants::new("directory", "north").unwrap();
    restarted.reload(&path, &pin, &reviewer).unwrap();
    assert!(begin(&restarted).is_err());
    fs::write(&path, ONE).unwrap();
    assert!(restarted.reload(&path, &pin, &reviewer).is_err());
    assert!(begin(&restarted).is_err());
}
