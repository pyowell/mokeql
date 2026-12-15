//! Dedicated, non-resuming TLS 1.3. Never inherit platform trust roots.
use serde::Deserialize;
use std::{path::PathBuf, sync::Arc};
use tokio_rustls::{
    TlsAcceptor,
    rustls::{
        RootCertStore, ServerConfig,
        pki_types::{CertificateDer, CertificateRevocationListDer, PrivateKeyDer, pem::PemObject},
        server::WebPkiClientVerifier,
        version::TLS13,
    },
};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Tls {
    pub chain: PathBuf,
    pub key: PathBuf,
    pub client_ca: PathBuf,
    pub crl: PathBuf,
}

impl Tls {
    pub(super) fn load(&self) -> anyhow::Result<TlsAcceptor> {
        let chain = CertificateDer::pem_file_iter(&self.chain)?.collect::<Result<Vec<_>, _>>()?;
        let key = PrivateKeyDer::from_pem_file(&self.key)?;
        let roots =
            CertificateDer::pem_file_iter(&self.client_ca)?.collect::<Result<Vec<_>, _>>()?;
        anyhow::ensure!(roots.len() == 1 && !chain.contains(&roots[0]), "preview CA");
        let mut store = RootCertStore::empty();
        for root in roots {
            store.add(root)?;
        }
        let crls = CertificateRevocationListDer::pem_file_iter(&self.crl)?
            .collect::<Result<Vec<_>, _>>()?;
        anyhow::ensure!(!crls.is_empty(), "preview CRL");
        let verifier = WebPkiClientVerifier::builder(Arc::new(store))
            .with_crls(crls)
            .enforce_revocation_expiration()
            .build()?;
        let mut config = ServerConfig::builder_with_protocol_versions(&[&TLS13])
            .with_client_cert_verifier(verifier)
            .with_single_cert(chain, key)?;
        config.send_tls13_tickets = 0;
        Ok(TlsAcceptor::from(Arc::new(config)))
    }
}

use super::gateway::{Gateway, unavailable};
use sha2::{Digest as _, Sha256};
use std::{
    net::{IpAddr, SocketAddr},
    time::Duration,
};
use tokio::{net::TcpListener, task::JoinSet, time::timeout};
use tracing::instrument::WithSubscriber as _;

pub(super) struct Listener {
    socket: TcpListener,
    acceptor: TlsAcceptor,
}

fn private(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => ip.is_private() || ip.is_loopback(),
        IpAddr::V6(ip) => ip.is_unique_local() || ip.is_loopback(),
    }
}

impl Listener {
    pub fn bind(address: SocketAddr, tls: &Tls) -> anyhow::Result<Self> {
        anyhow::ensure!(private(address.ip()), "preview address");
        let acceptor = tls.load()?;
        let socket = std::net::TcpListener::bind(address)?;
        socket.set_nonblocking(true)?;
        Ok(Self {
            socket: TcpListener::from_std(socket)?,
            acceptor,
        })
    }

    #[cfg(test)]
    pub fn address(&self) -> SocketAddr {
        self.socket.local_addr().unwrap()
    }

    pub async fn serve(self, gateway: Arc<Gateway>) {
        let mut connections = JoinSet::new();
        loop {
            tokio::select! {
                biased;
                Some(_) = connections.join_next() => (),
                accepted = self.socket.accept() => {
                    let Ok((socket, peer)) = accepted else {
                        tokio::time::sleep(Duration::from_millis(100)).await;
                        continue;
                    };
                    if !private(peer.ip()) || connections.len() >= 16 {
                        continue;
                    }
                    let work = serve_connection(self.acceptor.clone(), socket, gateway.clone());
                    connections.spawn(work.with_subscriber(tracing::Dispatch::none()));
                }
            }
        }
    }
}

async fn serve_connection(
    acceptor: TlsAcceptor,
    socket: tokio::net::TcpStream,
    gateway: Arc<Gateway>,
) {
    let Ok(Ok(stream)) = timeout(Duration::from_secs(3), acceptor.accept(socket)).await else {
        return;
    };
    let Some(leaf) = stream
        .get_ref()
        .1
        .peer_certificates()
        .and_then(|chain| chain.first())
    else {
        return;
    };
    let fingerprint = Sha256::digest(leaf.as_ref()).into();
    let service =
        hyper::service::service_fn(move |request: hyper::Request<hyper::body::Incoming>| {
            let gateway = gateway.clone();
            async move {
                let response = gateway
                    .handle(fingerprint, request.map(axum::body::Body::new), unavailable)
                    .await;
                Ok::<_, std::convert::Infallible>(response)
            }
        });
    // One HTTP/1 request per verified peer. Bound slow heads,
    // bodies and readers as well as the work inside handle.
    let connection = hyper::server::conn::http1::Builder::new()
        .keep_alive(false)
        .max_buf_size(16_384)
        .max_headers(32)
        .serve_connection(hyper_util::rt::TokioIo::new(stream), service);
    let _ = timeout(Duration::from_secs(8), connection).await;
}
