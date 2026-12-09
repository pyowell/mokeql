//! The `mokeql` binary reads its connection bound (ADR 0020, section 4;
//! #165) from `--max-connections` and from `MOKEQL_MAX_CONNECTIONS`, and
//! rejects `0`. The serving itself is tested in `src/serve.rs`.
//!
//! Needs no services: the engine is started with `mokeql_names`' metadata
//! and only `/health` is asked, so its data connector is never called.

use std::io::{Read as _, Write as _};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// The binary under test, as Cargo built it for this test run.
const MOKEQL: &str = env!("CARGO_BIN_EXE_mokeql");

/// `mokeql` with the test metadata, no inherited environment, and `extra`
/// arguments and variables.
fn mokeql(args: &[&str], env: &[(&str, &str)]) -> Command {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/mokeql_names");
    let mut command = Command::new(MOKEQL);
    command
        .env_clear()
        .arg("--metadata-path")
        .arg(dir.join("metadata.json"))
        .arg("--authn-config-path")
        .arg(dir.join("auth_config.json"))
        .args(args)
        .envs(env.iter().copied());
    command
}

/// Kills the engine when the test ends, passed or not.
struct Engine(Child);

impl Drop for Engine {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// A port nothing listens on now.
fn free_port() -> u16 {
    TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

/// Sends `GET /health` on `stream` and reads the answer's head.
fn health(stream: &mut TcpStream) -> String {
    stream
        .write_all(b"GET /health HTTP/1.1\r\nhost: test\r\n\r\n")
        .unwrap();
    let mut answer = Vec::new();
    let mut buffer = [0; 1024];
    while !answer.windows(4).any(|w| w == b"\r\n\r\n") {
        let read = stream.read(&mut buffer).unwrap();
        if read == 0 {
            break;
        }
        answer.extend_from_slice(&buffer[..read]);
    }
    String::from_utf8_lossy(&answer).into_owned()
}

/// Starts the engine with a bound of 1, from `args` or `env`, and checks
/// that a first connection is served and kept while a second is refused
/// with the `503` and closed. `/graphql` would be refused the same way;
/// `/health` is exempt, so the second connection asks `/graphql`.
fn a_bound_of_one(args: &[&str], env: &[(&str, &str)]) {
    let port = free_port();
    let port_arg = port.to_string();
    let mut all = vec!["--host", "127.0.0.1", "--port", &port_arg];
    all.extend_from_slice(args);
    let _engine = Engine(
        mokeql(&all, env)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("mokeql starts"),
    );
    let address = SocketAddr::from((Ipv4Addr::LOCALHOST, port));

    // The first connection that is served holds the one slot.
    let started = Instant::now();
    let mut held = loop {
        if let Ok(mut stream) = TcpStream::connect(address) {
            stream
                .set_read_timeout(Some(Duration::from_secs(10)))
                .unwrap();
            if health(&mut stream).starts_with("HTTP/1.1 200") {
                break stream;
            }
        }
        assert!(
            started.elapsed() < Duration::from_secs(60),
            "mokeql did not serve /health on {address} within 60 s"
        );
        std::thread::sleep(Duration::from_millis(100));
    };

    let mut extra = TcpStream::connect(address).unwrap();
    extra
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    extra
        .write_all(b"POST /graphql HTTP/1.1\r\nhost: test\r\ncontent-length: 2\r\n\r\n{}")
        .unwrap();
    let mut answer = String::new();
    // Read to the end: the server closes the refused connection.
    extra.read_to_string(&mut answer).unwrap();
    assert!(answer.starts_with("HTTP/1.1 503"), "{answer}");
    assert!(
        answer.contains(&format!(
            "{}: connection_bound",
            mokeql_brand::OVERLOAD_REASON_HEADER
        )),
        "{answer}"
    );
    assert!(answer.contains("retry-after: 1"), "{answer}");

    assert!(health(&mut held).contains("HTTP/1.1 200"));
}

#[test]
fn the_bound_is_read_from_the_flag() {
    a_bound_of_one(&["--max-connections", "1"], &[]);
}

#[test]
fn the_bound_is_read_from_the_environment() {
    a_bound_of_one(&[], &[("MOKEQL_MAX_CONNECTIONS", "1")]);
}

#[test]
fn zero_is_rejected_from_the_flag_and_from_the_environment() {
    for (args, env) in [
        (&["--max-connections", "0"][..], &[][..]),
        (&[][..], &[("MOKEQL_MAX_CONNECTIONS", "0")][..]),
    ] {
        let output = mokeql(args, env).output().expect("mokeql runs");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(2), "{stderr}");
        assert!(stderr.contains("--max-connections"), "{stderr}");
        assert!(stderr.contains("does not mean unlimited"), "{stderr}");
    }
}
