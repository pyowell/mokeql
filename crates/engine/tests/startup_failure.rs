use std::process::Command;

#[test]
fn invalid_metadata_reports_startup_failure_and_exits_nonzero() {
    // A valid auth config is JSON, but it is not OpenDD metadata.
    let auth = "../../static/auth/noauth_config_v3.json";
    let output = Command::new(env!("CARGO_BIN_EXE_mokeql"))
        .env_clear()
        .args(["--authn-config-path", auth, "--metadata-path", auth])
        .output()
        .expect("run mokeql");

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("Error while starting up the engine:"),
        "missing startup diagnostic: {output:?}"
    );
    assert_eq!(output.status.code(), Some(1), "{stdout}");
}
