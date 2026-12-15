//! Public GraphQL requests against the two real binaries and an isolated Chinook database.
pub mod common;
use std::time::Duration;

use anyhow::{bail, Result};
use reqwest::Client;
use serde_json::{json, Value};
use tokio::process::{Child, Command};

const CONNECTOR_PORT: &str = "18080";
const ENGINE_PORT: &str = "13000";

fn address(port: &str) -> String {
    format!("http://127.0.0.1:{port}")
}

async fn start(client: &Client, command: &mut Command, url: &str) -> Result<Child> {
    let mut child = command.kill_on_drop(true).spawn()?;
    for _ in 0..100 {
        if let Some(status) = child.try_wait()? {
            bail!("{url} exited during startup ({status})");
        }
        if client
            .get(format!("{url}/health"))
            .send()
            .await
            .is_ok_and(|response| response.status().is_success())
        {
            return Ok(child);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    bail!("{url} did not become healthy")
}

async fn get(client: &Client, endpoint: &str) -> Result<Value> {
    let response = client
        .get(format!("{}/{endpoint}", address(CONNECTOR_PORT)))
        .send()
        .await?
        .error_for_status()?;
    Ok(serde_json::from_slice(&response.bytes().await?)?)
}

async fn graphql(client: &Client, query: &str, data: Value) -> Result<()> {
    let response = client
        .post(format!("{}/graphql", address(ENGINE_PORT)))
        .header("content-type", "application/json")
        .body(json!({"query": query}).to_string())
        .send()
        .await?
        .error_for_status()?;
    let body: Value = serde_json::from_slice(&response.bytes().await?)?;
    assert_eq!(body, json!({"data": data}), "{query}");
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn chinook_through_mokeql() -> Result<()> {
    let client = Client::builder().timeout(Duration::from_secs(15)).build()?;
    let deployment = common::fresh_deployments::FreshDeployment::create(
        common::database::MSSQLDatabaseConfig::original_db_config(),
        "static/tests",
        vec![],
    )
    .await?;
    let log_path = "../../target/chinook-connector.log";
    let log = std::fs::File::create(log_path)?;
    let mut connector = start(
        &client,
        Command::new(env!("CARGO_BIN_EXE_mokeql-sqlserver"))
            .env_clear()
            .env("CONNECTION_URI", &deployment.connection_uri)
            .env("RUST_LOG", "info")
            .stdout(log.try_clone()?)
            .stderr(log)
            .env("MOKEQL_CONFIGURATION_DIRECTORY", "../../static")
            .env("MOKEQL_CONNECTOR_HOST", "127.0.0.1")
            .env("MOKEQL_CONNECTOR_PORT", CONNECTOR_PORT)
            .arg("serve"),
        &address(CONNECTOR_PORT),
    )
    .await?;

    // Import the live NDC schema. A hand-written substitute can hide protocol drift.
    let mut metadata: Value = serde_json::from_str(include_str!("engine/metadata.json"))?;
    let capabilities = get(&client, "capabilities").await?;
    assert_eq!(capabilities["version"], "0.1.6");
    metadata["subgraphs"][0]["objects"]
        .as_array_mut()
        .unwrap()
        .push(json!({
            "kind": "DataConnectorLink", "version": "v1",
            "definition": {
                "name": "db", "url": {"singleUrl": {"value": address(CONNECTOR_PORT)}}, "headers": {},
                "schema": {"version": "v0.1", "schema": get(&client, "schema").await?,
                           "capabilities": capabilities}
            }
        }));
    let path = "../../target/chinook-metadata.json";
    std::fs::write(path, serde_json::to_vec(&metadata)?)?;
    let _engine = start(
        &client,
        Command::new("../../../../target/debug/mokeql")
            .env_clear()
            .args(["--host", "127.0.0.1", "--port", ENGINE_PORT])
            .args(["--authn-config-path", "tests/engine/auth.json"])
            .args(["--metadata-path", path]),
        &address(ENGINE_PORT),
    )
    .await?;

    graphql(
        &client,
        "{ artists(where: {ArtistId: {_lt: 5}}, order_by: {ArtistId: Desc}, offset: 1, limit: 2) { ArtistId Name } }",
        json!({"artists": [{"ArtistId": 3, "Name": "Aerosmith"}, {"ArtistId": 2, "Name": "Accept"}]}),
    )
    .await?;

    // Both artists have two albums. Only artist 1 is in this session's scope.
    graphql(
        &client,
        "{ artists(where: {ArtistId: {_lt: 3}}, order_by: {ArtistId: Asc}) {
            ArtistId albums(order_by: {AlbumId: Asc}) { AlbumId Title }
        } albumsAggregate { _count } albums(where: {AlbumId: {_eq: 2}}) { Title } }",
        json!({
            "artists": [
                {"ArtistId": 1, "albums": [
                    {"AlbumId": 1, "Title": "For Those About To Rock We Salute You"},
                    {"AlbumId": 4, "Title": "Let There Be Rock"}
                ]},
                {"ArtistId": 2, "albums": []}
            ],
            "albumsAggregate": {"_count": 2},
            "albums": []
        }),
    )
    .await?;

    graphql(
        &client,
        r#"mutation { recordArtist(ArtistId: 9001, Name: "Test Quartet") {
            affected_rows returning { ArtistId Name }
        } }"#,
        json!({"recordArtist": {
            "affected_rows": 1, "returning": [{"ArtistId": 9001, "Name": "Test Quartet"}]
        }}),
    )
    .await?;
    graphql(
        &client,
        "{ artists(where: {ArtistId: {_eq: 9001}}) { Name } }",
        json!({"artists": [{"Name": "Test Quartet"}]}),
    )
    .await?;

    connector.kill().await?;
    let logs = std::fs::read_to_string(log_path)?;
    assert!(logs.contains("Starting server on"));
    for sensitive in [
        "Test Quartet",
        "QueryRequest",
        "MutationRequest",
        "Generated SQL",
        "SELECT ",
    ] {
        assert!(!logs.contains(sensitive), "connector logged {sensitive}");
    }
    Ok(())
}
