//! The `mokeql` binary reads its connection bound (ADR 0020, section 4;
//! #165) from `--max-connections` and from `MOKEQL_MAX_CONNECTIONS`, and
//! rejects `0`. `/health` answers `503` while the node is full (#175), on
//! the connections it holds and on one past the bound, and `/metrics` is
//! still answered. The serving itself is tested in `src/serve.rs`.
//!
//! Needs no services: the engine is started with `mokeql_names`' metadata
//! and only `/health`, `/metrics` and a refused `/graphql` are asked, so its
//! data connector is never called.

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

/// Starts the engine on a free port with `args` and `env`.
fn start(args: &[&str], env: &[(&str, &str)]) -> (Engine, SocketAddr) {
    let port = free_port();
    let port_arg = port.to_string();
    let mut all = vec!["--host", "127.0.0.1", "--port", &port_arg];
    all.extend_from_slice(args);
    let engine = Engine(
        mokeql(&all, env)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("mokeql starts"),
    );
    (engine, SocketAddr::from((Ipv4Addr::LOCALHOST, port)))
}

/// The first connection the engine answers `/health` on, with that answer's
/// head, once it is up. It holds a slot.
fn first_connection(address: SocketAddr) -> (TcpStream, String) {
    let started = Instant::now();
    loop {
        if let Ok(mut stream) = connect(address) {
            let answer = health(&mut stream);
            if answer.starts_with("HTTP/1.1 ") {
                return (stream, answer);
            }
        }
        assert!(
            started.elapsed() < Duration::from_secs(60),
            "mokeql did not answer /health on {address} within 60 s"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn connect(address: SocketAddr) -> std::io::Result<TcpStream> {
    let stream = TcpStream::connect(address)?;
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    Ok(stream)
}

/// Sends `GET /health` on `stream` and reads the answer's head.
fn health(stream: &mut TcpStream) -> String {
    get(stream, "/health")
}

/// Sends `GET <path>` on `stream` and reads the answer: its head and as
/// much body as its `content-length` says.
fn get(stream: &mut TcpStream, path: &str) -> String {
    stream
        .write_all(format!("GET {path} HTTP/1.1\r\nhost: test\r\n\r\n").as_bytes())
        .unwrap();
    let mut answer = Vec::new();
    let mut buffer = [0; 4096];
    loop {
        let text = String::from_utf8_lossy(&answer).into_owned();
        if let Some((head, body)) = text.split_once("\r\n\r\n") {
            let length = head
                .lines()
                .find_map(|l| l.strip_prefix("content-length: "))
                .and_then(|n| n.parse::<usize>().ok())
                .unwrap_or(0);
            if body.len() >= length {
                return text;
            }
        }
        let read = stream.read(&mut buffer).unwrap();
        if read == 0 {
            return text;
        }
        answer.extend_from_slice(&buffer[..read]);
    }
}

/// Whether the server has closed `stream` within the read timeout: a read
/// finds its end (or a reset).
fn closed(stream: &mut TcpStream) -> bool {
    match stream.read(&mut [0; 64]) {
        Ok(read) => read == 0,
        Err(error) => !matches!(
            error.kind(),
            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
        ),
    }
}

fn assert_full(answer: &str) {
    assert!(answer.starts_with("HTTP/1.1 503"), "{answer}");
    assert!(answer.contains("\r\nretry-after: 1\r\n"), "{answer}");
    assert!(
        answer.contains(&format!(
            "\r\n{}: connection_bound\r\n",
            mokeql_brand::OVERLOAD_REASON_HEADER
        )),
        "{answer}"
    );
}

/// Starts the engine with a bound of 1, from `args` or `env`, and checks
/// that a first connection is served and kept while a second is refused
/// with the `503` and closed. The first connection holds the one slot, so
/// the node is full from then on and its `/health` answers the `503` (#175).
fn a_bound_of_one(args: &[&str], env: &[(&str, &str)]) {
    let (_engine, address) = start(args, env);
    let (mut held, answer) = first_connection(address);
    assert_full(&answer);

    let mut extra = connect(address).unwrap();
    extra
        .write_all(b"POST /graphql HTTP/1.1\r\nhost: test\r\ncontent-length: 2\r\n\r\n{}")
        .unwrap();
    let mut answer = String::new();
    // Read to the end: the server closes the refused connection.
    extra.read_to_string(&mut answer).unwrap();
    assert_full(&answer);

    // The held connection is still served.
    assert_full(&health(&mut held));
}

#[test]
fn the_bound_is_read_from_the_flag() {
    a_bound_of_one(&["--max-connections", "1"], &[]);
}

#[test]
fn the_bound_is_read_from_the_environment() {
    a_bound_of_one(&[], &[("MOKEQL_MAX_CONNECTIONS", "1")]);
}

/// With a bound of 2: `/health` is `200` on the first connection, `503` on
/// both once the second connects, and on a third past the bound, which is
/// then closed; `/metrics` answers on a connection at the bound and on one
/// past it; when the second closes, `/health` is `200` again.
#[test]
fn health_answers_503_while_the_node_is_full() {
    let (_engine, address) = start(&["--max-connections", "2"], &[]);
    let (mut first, answer) = first_connection(address);
    assert!(answer.starts_with("HTTP/1.1 200"), "one of two: {answer}");
    assert!(!answer.contains(mokeql_brand::OVERLOAD_REASON_HEADER));

    // The second connection fills the node: both are answered the 503 and
    // kept.
    let mut second = connect(address).unwrap();
    assert_full(&health(&mut second));
    assert_full(&health(&mut second));
    assert_full(&health(&mut first));
    let metrics = get(&mut first, "/metrics");
    assert!(metrics.starts_with("HTTP/1.1 200"), "{metrics}");
    assert!(
        metrics.contains("\nmokeql_connections_open 2\n"),
        "{metrics}"
    );

    // Past the bound: `/health` gets the 503, `/metrics` is served; both
    // connections are closed after the answer.
    let mut past = connect(address).unwrap();
    assert_full(&health(&mut past));
    assert!(closed(&mut past), "the refused connection is closed");
    let mut past = connect(address).unwrap();
    let metrics = get(&mut past, "/metrics");
    assert!(metrics.starts_with("HTTP/1.1 200"), "{metrics}");
    assert!(
        metrics.contains("\nmokeql_connections_refused_total 2\n"),
        "{metrics}"
    );
    assert!(closed(&mut past), "the refused connection is closed");

    // A slot frees once the second closes.
    drop(second);
    let started = Instant::now();
    loop {
        let answer = health(&mut first);
        if answer.starts_with("HTTP/1.1 200") {
            break;
        }
        assert_full(&answer);
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "still full 10 s after a connection closed"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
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
