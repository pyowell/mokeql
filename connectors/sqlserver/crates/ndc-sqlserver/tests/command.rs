use std::process::Command;

#[test]
fn serve_documents_mokeql_settings_without_printing_the_token() {
    let output = Command::new(env!("CARGO_BIN_EXE_mokeql-sqlserver"))
        .args(["serve", "--help"])
        .env("MOKEQL_SERVICE_TOKEN_SECRET", "hidden-marker")
        .output()
        .unwrap();
    assert!(output.status.success());
    let help = String::from_utf8(output.stdout).unwrap();
    for name in [
        "MOKEQL_CONFIGURATION_DIRECTORY",
        "MOKEQL_CONNECTOR_HOST",
        "MOKEQL_CONNECTOR_PORT",
        "MOKEQL_SERVICE_TOKEN_SECRET",
        "MOKEQL_MAX_REQUEST_SIZE",
    ] {
        assert!(help.contains(name), "{name} absent from serve help");
    }
    assert!(!help.contains("hidden-marker"));
}
