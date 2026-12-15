use super::super::Args;
use super::{Frontend, Principal, runtime::OperatorGrants};
use clap::Parser as _;
use std::fs;

const EMPTY: &str = r#"{"version":"v1","grants":[]}"#;
fn expires_in(ms: u64) -> u64 {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap();
    u64::try_from(now.as_millis()).unwrap() + ms
}

fn grant_file(expiry: u64) -> String {
    r#"{"version":"v1","grants":[{
    "id":"g-1","operator":{"issuer":"directory","subject":"support"},
    "frontend":"graphql","tenant":"north","targets":["café","reader"],
    "expiresAtMs":EXPIRY,"ticket":"OPS-42"
}]}"#
        .replace("EXPIRY", &expiry.to_string())
}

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
    let expiry = expires_in(3_600_000);
    let input = grant_file(expiry);
    let report = diff(EMPTY, &input).await.unwrap();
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
    let expiry = expires_in(3_600_000);
    let input = grant_file(expiry);
    for bad in [
        input.replace("v1", "v2"),
        input.replace("\"version\":", "\"version\":\"v1\",\"version\":"),
        input.replace("\"grants\":", "\"extra\":true,\"grants\":"),
        input.replace("\"subject\":", r#""\u0073ubject":"other","subject":"#),
        input.replace("\"id\":", "\"id\":\"other\",\"id\":"),
        input.replace("\"issuer\":", "\"other\":false,\"issuer\":"),
        input.replace("\"operator\":", "\"approved\":true,\"operator\":"),
        input.replace(
            r#"{"issuer":"directory","subject":"support"}"#,
            r#"["directory","support"]"#,
        ),
        input.replace("graphql", "http"),
        input.replace("directory", "directory*"),
        input.replace("north", " "),
        input.replace("support", "support "),
        input.replace("OPS-42", ""),
        input.replace(r#","ticket":"OPS-42""#, ""),
        input.replace(&format!(r#""expiresAtMs":{expiry},"#), ""),
        grant_file(1),
        input.replace(r#""café","reader""#, ""),
        format!("{input} null"),
    ] {
        assert_eq!(diff(EMPTY, &bad).await, Err("grants invalid"));
    }
    let at_limit = format!("{input}{}", " ".repeat(65_536 - input.len()));
    assert!(diff(EMPTY, &at_limit).await.is_ok());
    assert_eq!(
        diff(EMPTY, &format!("{at_limit} ")).await,
        Err("grants oversized")
    );
    for target in [
        "",
        " ",
        "reader ",
        "*",
        "read*",
        "t?",
        "user[1]",
        "^abc$",
        "café",
        "support",
        "a{b",
        "a}b",
        "(a",
        "a)",
        "a+",
        "|",
        "|id",
        "provider|",
        "a|b|c",
        r"a\\b",
        "a%",
        "read\u{200b}er",
        "\u{200d}",
        "read\u{202e}er",
        "a\u{2066}b",
        "a\u{feff}",
        "a\u{034f}",
    ] {
        assert_eq!(
            diff(EMPTY, &input.replace("reader", target)).await,
            Err("grants invalid")
        );
    }
    let expired = grant_file(1);
    assert!(
        diff(&expired, EMPTY)
            .await
            .unwrap()
            .ends_with("grants added=0 removed=1 targets added=0 removed=2")
    );
}

#[tokio::test]
async fn provider_subjects_are_literals_and_invisible_identities_fail_closed() {
    let dir = tempfile::tempdir().unwrap();
    let input = grant_file(expires_in(3_600_000))
        .replace("support", "auth0|support")
        .replace("reader", "github|reader");
    let (path, pin) = approved(dir.path(), &input).await;
    let mut grants = OperatorGrants::new("directory", "north").unwrap();
    let operator = principal("directory", "auth0|support");
    for reviewer in [&operator, &principal("directory", "auth0|sup\u{200b}port")] {
        assert_eq!(grants.reload(&path, &pin, reviewer), Err("grant approval"));
    }
    grants
        .reload(&path, &pin, &principal("directory", "auth0|reviewer"))
        .unwrap();
    for target in ["github", "reader", "github|Reader"] {
        assert!(grants.begin(&operator, Frontend::Graphql, target).is_err());
    }
    assert!(
        grants
            .begin(&operator, Frontend::Graphql, "github|reader")
            .is_ok()
    );
    for field in ["directory", "support", "north", "g-1", "OPS-42"] {
        let hidden = input.replace(field, &format!("{field}\u{2060}"));
        assert_eq!(diff(EMPTY, &hidden).await, Err("grants invalid"));
    }
}

#[tokio::test]
async fn ids_are_immutable_and_a_request_cannot_match_two_grants() {
    let expiry = expires_in(3_600_000);
    let input = grant_file(expiry);
    let one: serde_json::Value = serde_json::from_str(&input).unwrap();
    let grant = &one["grants"][0];
    let pair = |other: &serde_json::Value| {
        serde_json::json!({"version":"v1","grants":[grant,other]}).to_string()
    };
    let mut other = grant.clone();
    other["targets"] = serde_json::json!(["third"]);
    assert_eq!(diff(EMPTY, &pair(&other)).await, Err("grants invalid"));
    other["id"] = serde_json::json!("g-2");
    assert!(diff(&input, &pair(&other)).await.is_ok());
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
        diff(&input, &input.replace("OPS-42", "OPS-43")).await,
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
async fn reviewer_must_belong_to_the_exact_pinned_issuer() {
    let expiry = expires_in(3_600_000);
    let input = grant_file(expiry);
    let dir = tempfile::tempdir().unwrap();
    let (path, pin) = approved(dir.path(), &input).await;
    let mut grants = OperatorGrants::new("directory", "north").unwrap();
    let operator = principal("directory", "support");
    for reviewer in [
        principal("directory/", "support"),
        principal("Directory", "support"),
        principal("other", "support"),
        principal("other", "reviewer"),
    ] {
        assert_eq!(grants.reload(&path, &pin, &reviewer), Err("grant approval"));
        assert!(
            grants
                .begin(&operator, Frontend::Graphql, "reader")
                .is_err()
        );
    }
}

#[tokio::test]
async fn only_independently_reviewed_bytes_authorize_an_exact_attempt() {
    let expiry = expires_in(3_600_000);
    let input = grant_file(expiry);
    let dir = tempfile::tempdir().unwrap();
    let (path, pin) = approved(dir.path(), &input).await;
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
    assert_eq!(evidence.expires_at_ms, expiry);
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
    fs::write(&path, format!("{input} ")).unwrap();
    assert_eq!(grants.reload(&path, &pin, &reviewer), Err("grant approval"));
    assert!(attempt(&grants).is_err());
    fs::remove_file(&pin).unwrap();
    assert!(grants.reload(&path, &pin, &reviewer).is_err());
    assert!(attempt(&grants).is_err());
}

#[tokio::test(start_paused = true)]
async fn revocation_wakes_pending_work_and_fences_dispatch_and_release_even_after_regrant() {
    let expiry = expires_in(3_600_000);
    let input = grant_file(expiry);
    let dir = tempfile::tempdir().unwrap();
    let (path, pin) = approved(dir.path(), &input).await;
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
    approved(dir.path(), &input).await;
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
    let (path, pin) = approved(dir.path(), &grant_file(expires_in(60_000))).await;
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

    let expiry = expires_in(3_600_000);
    let input = grant_file(expiry);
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
    let (path, pin) = approved(dir.path(), &input).await;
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
    fs::write(&path, &input).unwrap();
    assert!(restarted.reload(&path, &pin, &reviewer).is_err());
    assert!(begin(&restarted).is_err());
}

#[tokio::test]
async fn approval_cannot_grant_more_than_a_day_or_restart_with_an_expired_grant() {
    let valid = grant_file(expires_in(3_600_000));
    let too_long = grant_file(expires_in(25 * 3_600_000));
    assert_eq!(diff(EMPTY, &too_long).await, Err("grants invalid"));
    assert_eq!(
        diff(EMPTY, &grant_file(u64::MAX)).await,
        Err("grants invalid")
    );

    let mut mixed: serde_json::Value = serde_json::from_str(&valid).unwrap();
    let mut second = mixed["grants"][0].clone();
    second["id"] = serde_json::json!("g-2");
    second["targets"] = serde_json::json!(["expired"]);
    second["expiresAtMs"] = serde_json::json!(1);
    mixed["grants"].as_array_mut().unwrap().push(second);
    // An expired release still has a reviewable base digest. Use that exact
    // pin to exercise restart independently of pin mismatch.
    for bytes in [mixed.to_string(), too_long] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("grants.json");
        let pin = dir.path().join("approved");
        let report = diff(&bytes, EMPTY).await.unwrap();
        fs::write(&path, bytes).unwrap();
        fs::write(
            &pin,
            report
                .lines()
                .next()
                .unwrap()
                .strip_prefix("base sha256 ")
                .unwrap(),
        )
        .unwrap();
        let mut restarted = OperatorGrants::new("directory", "north").unwrap();
        assert_eq!(
            restarted.reload(&path, &pin, &principal("directory", "reviewer")),
            Err("grants invalid")
        );
        assert!(
            restarted
                .begin(
                    &principal("directory", "support"),
                    Frontend::Graphql,
                    "reader"
                )
                .is_err()
        );
    }
}

#[cfg(unix)]
#[tokio::test]
async fn non_regular_files_cannot_block_grant_or_pin_loading() {
    use rustix::fs::{CWD, Mode, mkfifoat};
    let dir = tempfile::tempdir().unwrap();
    let (path, pin) = approved(dir.path(), EMPTY).await;
    let reviewer = principal("directory", "reviewer");
    let mut grants = OperatorGrants::new("directory", "north").unwrap();
    assert_eq!(
        grants.reload(std::path::Path::new("/dev/null"), &pin, &reviewer),
        Err("grants unreadable")
    );
    let fifo = dir.path().join("pipe");
    mkfifoat(CWD, &fifo, Mode::RUSR | Mode::WUSR).unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    // No writer. A blocking open must fail the test instead of hanging it.
    let worker = std::thread::spawn(move || {
        let grant_result = grants.reload(&fifo, &pin, &reviewer);
        let pin_result = grants.reload(&path, &fifo, &reviewer);
        tx.send((grant_result, pin_result)).unwrap();
    });
    let results = rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
    worker.join().unwrap();
    assert_eq!(results, (Err("grants unreadable"), Err("grant approval")));
}

#[tokio::test]
async fn reload_cannot_complete_in_the_middle_of_dispatch() {
    use std::sync::mpsc;
    use std::time::Duration;

    let dir = tempfile::tempdir().unwrap();
    let (path, pin) = approved(dir.path(), &grant_file(expires_in(3_600_000))).await;
    let mut grants = OperatorGrants::new("directory", "north").unwrap();
    let reviewer = principal("directory", "reviewer");
    grants.reload(&path, &pin, &reviewer).unwrap();
    let pending = grants
        .begin(
            &principal("directory", "support"),
            Frontend::Graphql,
            "reader",
        )
        .unwrap();
    approved(dir.path(), EMPTY).await;

    let (started, ready) = mpsc::sync_channel(0);
    let (done, completion) = mpsc::channel();
    std::thread::scope(|scope| {
        pending
            .dispatch(|| {
                // Hold the handoff open while the other thread tries to revoke.
                let publisher = &mut grants;
                scope.spawn(move || {
                    started.send(()).unwrap();
                    publisher.reload(&path, &pin, &reviewer).unwrap();
                    done.send(()).unwrap();
                });
                ready.recv_timeout(Duration::from_secs(5)).unwrap();
                assert_eq!(
                    completion.recv_timeout(Duration::from_millis(100)),
                    Err(mpsc::RecvTimeoutError::Timeout)
                );
            })
            .unwrap();
    });
    completion.try_recv().unwrap();
    assert_eq!(
        pending.release(|| panic!("late result")),
        Err("preview denied")
    );
}
