//! A fixed endpoint and service credential per generation. The only per-request
//! input to the HTTP client is the verified principal.
use super::{
    Denied, EntitlementResolver, Limits, Lookup, Mapping, Provider, Resolution, Value, Variables,
    map_rows,
};
use anyhow::{Result, ensure};
use mokeql_metadata::entitlements::{Api, source_json};
use reqwest::{
    Client, StatusCode, Url,
    header::{AUTHORIZATION, HeaderValue},
};
use std::{collections::BTreeSet, time::Duration};
use tokio::time::{Instant, timeout_at};

pub(super) struct Endpoint {
    issuer: String,
    client: Client,
    url: Url,
    credential: HeaderValue,
    mapping: Vec<Mapping>,
    fields: BTreeSet<String>,
    limits: Limits,
    timeout: Duration,
}

impl Endpoint {
    pub(super) fn new(
        api: &Api,
        issuer: String,
        provider: &Provider,
        limits: Limits,
    ) -> Result<Self> {
        let fields: BTreeSet<_> = provider.mapping.iter().map(|m| m.field.clone()).collect();
        ensure!(
            !fields.contains("issuer") && !fields.contains("userId"),
            "reserved entitlement API identity field"
        );
        let token = api.bearer_token()?;
        ensure!(
            !token.is_empty() && token.bytes().all(|b| b.is_ascii_graphic()),
            "invalid entitlement API credential"
        );
        let mut credential = HeaderValue::from_str(&format!("Bearer {token}"))
            .map_err(|_| anyhow::anyhow!("invalid entitlement API credential"))?;
        credential.set_sensitive(true);
        let client = Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .no_proxy()
            .no_gzip()
            .no_zstd()
            .no_brotli()
            .no_deflate()
            .build()
            .map_err(|_| anyhow::anyhow!("cannot prepare entitlement API client"))?;
        Ok(Self {
            issuer,
            client,
            url: api.url().0.clone(),
            credential,
            mapping: provider.mapping.clone(),
            fields,
            limits,
            timeout: Duration::from_millis(provider.timeout_ms.into()),
        })
    }

    async fn read(&self, subject: &str) -> Result<Variables, Denied> {
        let mut response = self
            .client
            .post(self.url.clone())
            .header(AUTHORIZATION, self.credential.clone())
            .json(&serde_json::json!({"issuer":self.issuer,"userId":subject}))
            .send()
            .await
            .map_err(|_| Denied::Unavailable)?;
        if response.status() != StatusCode::OK {
            return Err(Denied::Unavailable);
        }
        if response
            .content_length()
            .is_some_and(|len| len > self.limits.bytes as u64)
        {
            return Err(Denied::TooLarge);
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| Denied::Unavailable)? {
            if chunk.len() > self.limits.bytes - bytes.len() {
                return Err(Denied::TooLarge);
            }
            bytes.extend_from_slice(&chunk);
        }
        let Some(Value::Array(rows)) = source_json(&bytes) else {
            return Err(Denied::Malformed);
        };
        if rows.len().saturating_mul(self.mapping.len()) > self.limits.entries {
            return Err(Denied::TooLarge);
        }
        for row in &rows {
            let object = row.as_object().ok_or(Denied::Malformed)?;
            if row["issuer"] != self.issuer || row["userId"] != subject {
                return Err(Denied::Invalid);
            }
            if object.keys().any(|key| {
                !matches!(key.as_str(), "issuer" | "userId") && !self.fields.contains(key)
            }) {
                return Err(Denied::Malformed);
            }
        }
        map_rows(&self.mapping, &rows, self.limits)
    }
}

impl EntitlementResolver for Endpoint {
    fn resolve<'a>(&'a self, lookup: Lookup<'a>) -> Resolution<'a> {
        Box::pin(async move {
            if lookup.principal.issuer() != self.issuer {
                return Err(Denied::Invalid);
            }
            let deadline = Instant::now() + self.timeout;
            let answer = timeout_at(deadline, self.read(lookup.principal.subject()))
                .await
                .map_err(|_| Denied::Timeout)?;
            // A synchronous parse and mapping can finish in the final poll
            // without yielding to the timeout. Never publish a late result.
            if Instant::now() >= deadline {
                return Err(Denied::Timeout);
            }
            answer
        })
    }
}
