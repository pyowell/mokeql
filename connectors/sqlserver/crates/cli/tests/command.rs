use std::process::Command;

#[test]
fn initialize_describes_the_local_connector() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("config");
    let manifest = dir.path().join("manifest.yaml");
    std::fs::write(&manifest, "[]").unwrap();
    let status = Command::new(env!("CARGO_BIN_EXE_mokeql-sqlserver-cli"))
        .env("MOKEQL_PLUGIN_CONNECTOR_CONTEXT_PATH", &config)
        .args(["initialize", "--with-metadata", "--binary-cli-manifest"])
        .arg(manifest)
        .status()
        .unwrap();
    assert!(status.success());
    let metadata =
        std::fs::read_to_string(config.join(".mokeql-connector/connector-metadata.yaml")).unwrap();
    assert!(metadata.contains("mokeql-sqlserver-cli update"));
    assert!(metadata.contains("mokeql-sqlserver:local"));
    assert!(metadata.contains("CONNECTION_URI"));
}
