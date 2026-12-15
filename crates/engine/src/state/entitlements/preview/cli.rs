use super::{deployment::read, gateway::MAX_BYTES};
use reqwest::{Certificate, Client, Identity, Url};
use std::{path::PathBuf, time::Duration};

/// Run one read on a private preview listener.
#[derive(clap::Parser)]
#[command(name = "preview")]
pub struct Args {
    /// Private HTTPS URL ending in /graphql or /mcp.
    #[arg(long)]
    endpoint: String,
    /// Dedicated server CA certificate in PEM format.
    #[arg(long)]
    ca: PathBuf,
    /// Client certificate chain and private key in one PEM file.
    #[arg(long)]
    identity: PathBuf,
    /// File containing the preview-scoped bearer token.
    #[arg(long)]
    token_file: PathBuf,
    /// File containing the complete private JSON request.
    #[arg(long)]
    request: PathBuf,
    /// Protocol version for MCP discovery.
    #[arg(long, default_value = "2026-07-28", value_parser = ["2025-11-25", "2026-07-28"])]
    protocol_version: String,
}

impl Args {
    pub async fn run(&self) -> Result<String, &'static str> {
        self.send()
            .await
            .map_err(|_| "preview unavailable or denied")
    }

    async fn send(&self) -> anyhow::Result<String> {
        let url = Url::parse(&self.endpoint)?;
        anyhow::ensure!(
            url.scheme() == "https"
                && url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none()
                && matches!(url.path(), "/mcp" | "/graphql")
        );
        let mcp = url.path() == "/mcp";
        let client = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .tls_built_in_root_certs(false)
            .add_root_certificate(Certificate::from_pem(&read(&self.ca)?)?)
            .min_tls_version(reqwest::tls::Version::TLS_1_3)
            .identity(Identity::from_pem(&read(&self.identity)?)?)
            .timeout(Duration::from_secs(12))
            .build()?;
        let token = String::from_utf8(read(&self.token_file)?)?;
        let token = token.trim_end();
        anyhow::ensure!(!token.is_empty());
        let mut request = client
            .post(url)
            .bearer_auth(token)
            .header("content-type", "application/json")
            .body(read(&self.request)?);
        if mcp {
            request = request
                .header("mcp-protocol-version", &self.protocol_version)
                .header("mcp-method", "tools/list");
        }
        let bytes = super::bounded_reply(request.send().await?, MAX_BYTES)
            .await
            .map_err(|_| anyhow::anyhow!("invalid reply"))?;
        let value = mokeql_metadata::entitlements::source_json(&bytes)
            .ok_or_else(|| anyhow::anyhow!("invalid reply"))?;
        anyhow::ensure!(if mcp {
            value["tools"].is_array()
        } else {
            value["data"].is_object()
        });
        let result = serde_json::to_string_pretty(&value)?;
        anyhow::ensure!(!result.contains(token) && !result.contains("PRIVATE KEY-----"));
        Ok(format!(
            "Preview, intersection of operator and target\n{result}"
        ))
    }
}
