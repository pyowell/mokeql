//! A fixed endpoint and service credential per generation. The only per-request
//! input to the HTTP client is the verified principal.
use super::{
    Denied, EntitlementResolver, Limits, Lookup, Mapping, Provider, Resolution, Value, Variables,
    map_rows,
};
use anyhow::{Result, ensure};
use mokeql_metadata::entitlements::{Api, DestinationPolicy, source_json};
use reqwest::{
    Client, StatusCode, Url,
    dns::{Addrs, Name, Resolve, Resolving},
    header::{AUTHORIZATION, HeaderValue},
};
use std::{collections::BTreeSet, sync::Arc, time::Duration};
use tokio::time::{Instant, timeout_at};
use tracing::{Dispatch, instrument::WithSubscriber as _};

struct ApiResolver<F> {
    policy: DestinationPolicy,
    lookup: F,
}

impl<F: Fn(Name) -> Resolving + Send + Sync> Resolve for ApiResolver<F> {
    fn resolve(&self, name: Name) -> Resolving {
        const UNAVAILABLE: &str = "entitlement API destination unavailable";
        let lookup = (self.lookup)(name);
        let policy = self.policy;
        Box::pin(async move {
            // Give the connector only vetted sockets from this lookup.
            // Its retries across addresses must never see a blocked answer.
            let mut allowed = lookup
                .await
                .map_err(|_| UNAVAILABLE)?
                .filter(move |addr| policy.allows(addr.ip()))
                .peekable();
            allowed.peek().ok_or(UNAVAILABLE)?;
            Ok(Box::new(allowed) as Addrs)
        })
    }
}

fn lookup_host(name: Name) -> Resolving {
    Box::pin(async move {
        // A zero port leaves the choice of port to the original URL.
        let addresses = tokio::net::lookup_host((name.as_str().to_owned(), 0)).await?;
        Ok(Box::new(addresses) as Addrs)
    })
}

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
            .dns_resolver(Arc::new(ApiResolver {
                policy: api.destinations,
                lookup: lookup_host,
            }))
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

    fn request(&self, subject: &str) -> reqwest::RequestBuilder {
        self.client
            .post(self.url.clone())
            .header(AUTHORIZATION, self.credential.clone())
            .json(&serde_json::json!({"issuer":self.issuer,"userId":subject}))
    }

    // Only release review distinguishes an unknown subject from other denials.
    // Ignore the body entirely, including on an unexpected success.
    pub(super) async fn probe_missing(&self, subject: &str) -> Result<bool, Denied> {
        let deadline = Instant::now() + self.timeout;
        let send = async { self.request(subject).send().await }.with_subscriber(Dispatch::none());
        let response = timeout_at(deadline, send)
            .await
            .map_err(|_| Denied::Timeout)?
            .map_err(|_| Denied::Unavailable)?;
        if Instant::now() >= deadline {
            return Err(Denied::Timeout);
        }
        match response.status() {
            StatusCode::NOT_FOUND => Ok(true),
            StatusCode::OK => Ok(false),
            _ => Err(Denied::Unavailable),
        }
    }

    async fn read(&self, subject: &str) -> Result<Variables, Denied> {
        let mut response = self
            .request(subject)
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
            // reqwest logs the URI before DNS even for a blocked answer.
            // Suppress transport events only while polling this lookup.
            let read = self
                .read(lookup.principal.subject())
                .with_subscriber(Dispatch::none());
            let answer = timeout_at(deadline, read)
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::SocketAddr;

    fn answer(addresses: &'static [&'static str]) -> Resolving {
        Box::pin(async move { Ok(Box::new(addresses.iter().map(|s| s.parse().unwrap())) as Addrs) })
    }

    #[tokio::test]
    async fn api_dns_filters_every_answer_on_each_connection() {
        // One name changes from mixed A/AAAA records to blocked records only.
        let answers = std::sync::Mutex::new(
            [
                answer(&[
                    "10.0.0.1:0",
                    "[2001:db8::1]:0",
                    "[::192.168.0.1]:0",
                    "192.0.2.1:0",
                    "127.0.0.1:0",
                ]),
                answer(&[
                    "[::ffff:127.0.0.1]:0",
                    "[fd00:ec2::254]:0",
                    "169.254.169.254:0",
                ]),
            ]
            .into_iter(),
        );
        let resolver = ApiResolver {
            policy: DestinationPolicy::default(),
            lookup: |name: Name| -> Resolving {
                assert_eq!(name.as_str(), "provider.invalid");
                answers.lock().unwrap().next().unwrap()
            },
        };
        let connect = || resolver.resolve("provider.invalid".parse().unwrap());
        assert_eq!(
            connect().await.unwrap().collect::<Vec<_>>(),
            ["[2001:db8::1]:0", "192.0.2.1:0"].map(|s| s.parse::<SocketAddr>().unwrap())
        );
        let error = connect().await.err().expect("blocked DNS answer");
        assert_eq!(error.to_string(), "entitlement API destination unavailable");
    }

    #[tokio::test]
    async fn api_dns_private_opt_in_keeps_metadata_and_loopback_out() {
        let api: Api = serde_json::from_value(serde_json::json!({
            "url": "https://provider.invalid",
            "bearerToken": {"valueFromEnv":"MOKEQL_TEST_TOKEN"},
            "allowPrivateAddresses": true
        }))
        .unwrap();
        let resolver = ApiResolver {
            policy: api.destinations,
            lookup: |_: Name| {
                answer(&[
                    "[::ffff:10.0.0.1]:0",
                    "127.0.0.1:0",
                    "[fd00:ec2::254]:0",
                    "[fc00::1]:0",
                    "[::169.254.169.254]:0",
                    "100.100.100.200:0",
                ])
            },
        };
        let allowed = resolver
            .resolve("provider.invalid".parse().unwrap())
            .await
            .unwrap();
        assert_eq!(
            allowed.collect::<Vec<_>>(),
            ["[::ffff:10.0.0.1]:0", "[fc00::1]:0"].map(|s| s.parse::<SocketAddr>().unwrap())
        );
    }
}
