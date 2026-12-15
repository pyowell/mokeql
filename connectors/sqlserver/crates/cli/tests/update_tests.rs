// MokeQL modified this upstream file: use the synthetic connection supplied by the test harness
mod common;

use tokio::fs;

use ndc_sqlserver_cli::*;
use ndc_sqlserver_configuration::environment::FixedEnvironment;
use ndc_sqlserver_configuration::RawConfiguration;
use ndc_sqlserver_configuration::{self as configuration};

#[tokio::test]
async fn test_update_configuration() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;

    let connection_uri =
        configuration::ConnectionUri(configuration::secret::Secret::FromEnvironment {
            variable: "CONNECTION_URI".into(),
        });

    {
        let configuration_file_path = dir.path().join("configuration.json");
        let input = configuration::RawConfiguration {
            mssql_connection_string: connection_uri.clone(),
            ..configuration::RawConfiguration::empty()
        };
        fs::write(
            configuration_file_path.clone(),
            serde_json::to_string(&input)?,
        )
        .await?;
    }

    let environment = FixedEnvironment::from([(
        "CONNECTION_URI".into(),
        std::env::var("MOKEQL_TEST_SQLSERVER_URI")?,
    )]);
    let context = Context {
        context_path: dir.path().to_owned(),
        environment,
        release_version: None,
    };
    run(Command::Update { subcommand: None }, context).await?;

    let configuration_file_path = dir.path().join("configuration.json");
    assert!(configuration_file_path.exists());
    let contents = fs::read_to_string(configuration_file_path).await?;
    common::assert_ends_with_newline(&contents);
    let output: RawConfiguration = serde_json::from_str(&contents)?;
    let configuration::RawConfiguration {
        mssql_connection_string,
        metadata,
        ..
    } = output;
    {
        assert_eq!(mssql_connection_string, connection_uri);
        let some_table_metadata = metadata.tables.0.get("Artist");
        assert!(some_table_metadata.is_some());
    }

    Ok(())
}
