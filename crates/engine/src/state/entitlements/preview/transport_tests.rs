use super::transport::Tls;
use sha2::{Digest as _, Sha256};
use std::{fs, path::Path, process::Command};

fn issue(dir: &Path, args: &str) {
    let output = Command::new("openssl")
        .current_dir(dir)
        .args(args.split_ascii_whitespace())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "certificate fixture generation failed"
    );
}

pub(super) fn pki(dir: &Path) {
    fs::write(dir.join("index"), "").unwrap();
    fs::write(dir.join("crlnumber"), "01\n").unwrap();
    fs::write(dir.join("serial"), "1000\n").unwrap();
    fs::write(
        dir.join("ca.cnf"),
        "[ca]
default_ca=test
[test]
database=index
serial=serial
certificate=root.pem
private_key=root.key
new_certs_dir=.
default_md=sha256
default_days=2
default_crl_days=2
crlnumber=crlnumber
policy=policy
[policy]
commonName=supplied
[server]
subjectAltName=IP:127.0.0.1
extendedKeyUsage=serverAuth
[client]
extendedKeyUsage=clientAuth
",
    )
    .unwrap();
    for ca in ["root", "other"] {
        issue(
            dir,
            &format!(
                "req -new -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -subj /CN={ca} -addext basicConstraints=critical,CA:TRUE -keyout {ca}.key -out {ca}.pem"
            ),
        );
    }
    for name in ["valid", "expired", "revoked", "foreign", "server"] {
        issue(
            dir,
            &format!(
                "req -new -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -subj /CN={name} -keyout {name}.key -out csr"
            ),
        );
        let args = match name {
            "expired" => "-extensions client -startdate 200101000000Z -enddate 200102000000Z",
            "server" => "-extensions server",
            "foreign" => "-extensions client -cert other.pem -keyfile other.key",
            _ => "-extensions client",
        };
        issue(
            dir,
            &format!("ca -config ca.cnf -batch -notext -in csr -out {name}.pem {args}"),
        );
    }
    issue(dir, "ca -config ca.cnf -revoke revoked.pem");
    issue(dir, "ca -config ca.cnf -gencrl -out crl.pem");
}

#[tokio::test]
async fn only_current_certificates_from_the_dedicated_ca_reach_http() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    pki(dir);
    let tls = Tls {
        chain: dir.join("server.pem"),
        key: dir.join("server.key"),
        client_ca: dir.join("root.pem"),
        crl: dir.join("crl.pem"),
    };
    let acceptor = tls.load().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    for name in ["valid", "", "expired", "revoked", "foreign"] {
        let mut client = reqwest::Client::builder().no_proxy().add_root_certificate(
            reqwest::Certificate::from_pem(&fs::read(&tls.client_ca).unwrap()).unwrap(),
        );
        if !name.is_empty() {
            let bytes = [
                fs::read(dir.join(format!("{name}.pem"))).unwrap(),
                fs::read(dir.join(format!("{name}.key"))).unwrap(),
            ]
            .concat();
            client = client.identity(reqwest::Identity::from_pem(&bytes).unwrap());
        }
        let connect = client
            .build()
            .unwrap()
            .get(format!("https://{addr}/"))
            .send();
        let (_, peer) =
            tokio::join!(connect, async {
                let (socket, _) = listener.accept().await.unwrap();
                acceptor.accept(socket).await.ok().map(|stream| {
                    Sha256::digest(&stream.get_ref().1.peer_certificates().unwrap()[0])
                })
            });
        assert_eq!(peer.is_some(), name == "valid", "{name}");
    }
    fs::write(&tls.crl, "invalid").unwrap();
    assert!(tls.load().is_err());
}

#[test]
fn private_http_never_serves_public_routes_or_returns_unplanned_data() {
    crate::write_journal::access::preview::isolated_node(async {
        use super::tests::{Fixture, RESOURCE, bearer, lines};
        use super::transport::Listener;
        use serde_json::json;
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        pki(dir);
        let tls = Tls {
            chain: dir.join("server.pem"),
            key: dir.join("server.key"),
            client_ca: dir.join("root.pem"),
            crl: dir.join("crl.pem"),
        };
        let pem = fs::read(dir.join("valid.pem")).unwrap();
        issue(dir, "x509 -in valid.pem -outform der -out valid.der");
        let fingerprint = Sha256::digest(fs::read(dir.join("valid.der")).unwrap()).into();
        let f = Fixture::bound(fingerprint).await;
        for address in ["0.0.0.0:0", "[::]:0", "192.0.2.1:0"] {
            assert!(Listener::bind(address.parse().unwrap(), &tls).is_err());
        }
        let listener = Listener::bind("127.0.0.1:0".parse().unwrap(), &tls).unwrap();
        let addr = listener.address();
        let task = tokio::spawn(listener.serve(std::sync::Arc::new(f.gateway)));
        let client = reqwest::Client::builder()
            .no_proxy()
            .add_root_certificate(
                reqwest::Certificate::from_pem(&fs::read(&tls.client_ca).unwrap()).unwrap(),
            )
            .identity(
                reqwest::Identity::from_pem(
                    &[pem, fs::read(dir.join("valid.key")).unwrap()].concat(),
                )
                .unwrap(),
            )
            .build()
            .unwrap();
        let response = client
            .post(format!("https://{addr}/mcp"))
            .bearer_auth(bearer("mokeql:preview mokeql:read", &json!(RESOURCE)))
            .json(&json!({"target":"reader"}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 403);
        assert!(response.bytes().await.unwrap().is_empty());
        let audit = lines(&f.preview);
        assert_eq!(audit[2]["phase"], "target_lookup");
        assert_eq!(audit[3]["outcome"], "denied");
        assert_eq!(audit[0]["certificate_sha256"], json!(fingerprint));
        let metrics = client
            .get(format!("https://{addr}/metrics"))
            .send()
            .await
            .unwrap();
        assert!(!metrics.status().is_success());
        task.abort();
    });
}

#[test]
fn deployment_requires_explicit_private_configuration_and_single_subject_per_leaf() {
    use super::deployment::Config;
    use serde_json::json;
    let document = json!({
        "issuer":"directory","reviewer":{"issuer":"directory","subject":"independent"},
        "grants":"grants.json","grantPin":"pin","lookup":"lookup.json",
        "journal":"log","checkpoint":"checkpoint",
        "tls":{"chain":"chain","key":"key","clientCa":"client","crl":"crl"},
        "certificates":{("ab".repeat(32)):"operator"}
    });
    let config = Config::parse(document.to_string().as_bytes()).unwrap();
    assert_eq!(config.address.to_string(), "127.0.0.1:9443");
    for bad in [
        json!({}),
        json!({"invalid":"subject"}),
        json!({("00".repeat(32)):""}),
    ] {
        let mut rejected = document.clone();
        rejected["certificates"] = bad;
        assert!(Config::parse(rejected.to_string().as_bytes()).is_err());
    }
}
