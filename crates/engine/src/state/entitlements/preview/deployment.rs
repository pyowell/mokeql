//! Process lifetime, independent of the public router and metadata versions.
use super::super::{
    authn::entitlements::Principal,
    issuer_lookup,
    release::operator_grants::{regular_file, runtime::OperatorGrants},
};
use super::{
    Generation, Journal, Refused,
    gateway::{Gateway, MAX_BYTES, digest},
    transport,
};
use serde::Deserialize;
use std::{
    collections::BTreeMap,
    io::Read as _,
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio::signal::unix::{SignalKind, signal};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Config {
    #[serde(default = "loopback")]
    pub address: SocketAddr,
    tls: transport::Tls,
    issuer: String,
    reviewer: Reviewer,
    grants: PathBuf,
    #[cfg(feature = "private-preview")]
    #[serde(default)]
    read_only: Option<super::gateway::ReadOnly>,
    grant_pin: PathBuf,
    lookup: PathBuf,
    journal: PathBuf,
    checkpoint: PathBuf,
    /// Keyed by the exact DER SHA-256. The entire file fits in MAX_BYTES.
    certificates: BTreeMap<String, String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Reviewer {
    issuer: String,
    subject: String,
}

fn loopback() -> SocketAddr {
    ([127, 0, 0, 1], 9443).into()
}

pub(super) fn read(path: &Path) -> anyhow::Result<Vec<u8>> {
    let mut bytes = vec![];
    regular_file(path)?
        .take(MAX_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    anyhow::ensure!(bytes.len() <= MAX_BYTES, "preview settings");
    Ok(bytes)
}

impl Config {
    pub fn parse(bytes: &[u8]) -> Result<Self, Refused> {
        let object = mokeql_metadata::entitlements::source_json(bytes).ok_or(Refused)?;
        if !object["reviewer"].is_object() || !object["tls"].is_object() {
            return Err(Refused);
        }
        let config: Self = serde_json::from_value(object).map_err(|_| Refused)?;
        if config.certificates.is_empty()
            || config
                .certificates
                .iter()
                .any(|(key, value)| digest(key).is_err() || !Principal::valid_part(value))
        {
            return Err(Refused);
        }
        Ok(config)
    }

    fn reload(&self, grants: &mut OperatorGrants) -> Result<(), Refused> {
        let reviewer = Principal::from_verified(&self.reviewer.issuer, &self.reviewer.subject)
            .ok_or(Refused)?;
        grants
            .reload(&self.grants, &self.grant_pin, &reviewer)
            .map_err(|_| Refused)
    }

    fn start(self, generation: Generation) -> anyhow::Result<Listener> {
        let config = issuer_lookup::Config::parse(&read(&self.lookup)?)?;
        let mut grants = OperatorGrants::new(&self.issuer, config.tenant()).map_err(|_| Refused)?;
        self.reload(&mut grants)?;
        let lookup = issuer_lookup::IssuerLookup::bind(&self.issuer, Some(config))?;
        let certificates = self
            .certificates
            .iter()
            .map(|(key, value)| Ok((digest(key)?, value.clone())))
            .collect::<Result<_, Refused>>()?;
        let journal = Journal::open(&self.journal, &self.checkpoint)?;
        let gateway = Arc::new(Gateway::new(
            generation,
            lookup,
            journal,
            grants,
            certificates,
            #[cfg(feature = "private-preview")]
            self.read_only.clone(),
        )?);
        let listener = transport::Listener::bind(self.address, &self.tls)?;
        let changes = signal(SignalKind::user_defined1())?;
        let task = tokio::spawn(serve(listener, changes, gateway.clone(), Arc::new(self)));
        Ok(Listener { gateway, task })
    }
}

async fn serve(
    listener: transport::Listener,
    mut changes: tokio::signal::unix::Signal,
    active: Arc<Gateway>,
    config: Arc<Config>,
) {
    let reload = async {
        while changes.recv().await.is_some() {
            let active = active.clone();
            let config = config.clone();
            let result = tokio::task::spawn_blocking(move || {
                let mut grants = active.grants.lock().map_err(|_| Refused)?;
                config.reload(&mut grants)
            })
            .await;
            if matches!(result, Ok(Ok(()))) {
                tracing::info!("preview grants published");
            } else {
                tracing::warn!("preview grants closed");
            }
        }
    };
    tokio::select! {
        ()=listener.serve(active.clone())=>(),
        ()=reload=>(),
    }
    active.retire();
}

pub struct Listener {
    gateway: Arc<Gateway>,
    task: tokio::task::JoinHandle<()>,
}

impl Listener {
    /// Only HTTP startup calls this, after the public socket has bound.
    pub async fn start(path: PathBuf, generation: Option<Generation>) -> Option<Self> {
        match tokio::task::spawn_blocking(move || {
            let generation = generation.ok_or(Refused)?;
            Config::parse(&read(&path)?)?.start(generation)
        })
        .await
        {
            Ok(Ok(listener)) => Some(listener),
            _ => None,
        }
    }

    pub fn retire(&self) {
        self.gateway.retire();
    }

    pub fn publish(&self, generation: Option<Generation>) {
        if generation.is_none_or(|next| self.gateway.publish(next).is_err()) {
            tracing::warn!("preview generation unavailable");
        }
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        self.retire();
        self.task.abort();
    }
}
