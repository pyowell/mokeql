//! Manual Linux exercise. There is no production switch for the test host.
#![allow(
    clippy::print_stdout,
    clippy::cast_precision_loss,
    reason = "opt-in measurements below 2^53"
)]
use latency_harness::{memory, stack::pinned, stats::Summary, workload::Workload};
use reqwest::Client;
use serde_json::{Value, json};
use std::{
    fs,
    path::Path,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};
use tokio::time::sleep;

mod connections;
mod host;
mod pairs;
mod probes;
mod report;
mod shapes;
mod traffic;

const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
const ENGINE: &str = "http://127.0.0.1:13000";
const NDC: &str = "http://127.0.0.1:18080";
const MIB: usize = 1 << 20;
const SEED: u64 = 134;
const SET: usize = 32768;
const CUT: usize = 4097;

fn limits(temp: bool) -> Value {
    json!({"roles":["holder"],"setRows":1000,"setBytes":SET,
        "memoryThreshold":if temp{CUT}else{SET},"maxLeases":if temp{8}else{0},
        "principalSets":3,"principalRows":1001,"principalBytes":SET+14,"nodeBytes":64*MIB})
}

fn leases() -> Value {
    json!({"leases":10,"rows":1000,"bytes":SET,"total_rows":8000,"total_bytes":8*SET,"seconds":960})
}

fn client() -> Client {
    Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(12))
        .build()
        .unwrap()
}

fn success(command: &mut Command) -> String {
    let result = command.output().expect("infrastructure: process launch");
    assert!(
        result.status.success(),
        "infrastructure: {} ({})",
        command.get_program().to_string_lossy(),
        result.status
    );
    String::from_utf8(result.stdout).unwrap()
}

struct Process(Child);
impl Process {
    fn check(&mut self) {
        if let Some(s) = self.0.try_wait().unwrap() {
            assert!(s.code().is_some(), "infrastructure: signal {s}");
            panic!("unexpected process exit {s}");
        }
    }
    async fn start(cmd: &mut Command, url: &str) -> Self {
        let mut child = Self(
            cmd.stdout(Stdio::null())
                .spawn()
                .expect("infrastructure: launch"),
        );
        let http = client();
        for _ in 0..250 {
            child.check();
            if http
                .get(url)
                .send()
                .await
                .is_ok_and(|r| r.status().is_success())
            {
                return child;
            }
            sleep(Duration::from_millis(40)).await;
        }
        panic!("infrastructure: listener readiness timeout")
    }
}
impl Drop for Process {
    fn drop(&mut self) {
        let status = self.0.try_wait().unwrap();
        let _ = self.0.kill();
        let _ = self.0.wait();
        if let Some(s) = status
            && s.code().is_none()
        {
            println!("infrastructure: child signal {s}");
        }
    }
}

struct Database(String);
impl Drop for Database {
    fn drop(&mut self) {
        let _ = Command::new("docker").args(["rm", "-f", &self.0]).output();
    }
}
impl Database {
    async fn new(password: &str) -> Self {
        let db = Self(
            success(
                Command::new("docker")
                    .args([
                        "run",
                        "--rm",
                        "-d",
                        "-p",
                        "127.0.0.1:64002:5432",
                        "--cpuset-cpus",
                        "6-7",
                        "-e",
                        "POSTGRES_PASSWORD",
                        "postgres:16",
                        "-F",
                        "-N",
                        "100",
                    ])
                    .env("POSTGRES_PASSWORD", password),
            )
            .trim()
            .to_owned(),
        );
        let start = Instant::now();
        while !Command::new("docker")
            .args([
                "exec",
                &db.0,
                "pg_isready",
                "-h",
                "127.0.0.1",
                "-U",
                "postgres",
            ])
            .output()
            .unwrap()
            .status
            .success()
        {
            assert!(
                start.elapsed().as_secs() < 90,
                "infrastructure: Postgres readiness"
            );
            sleep(Duration::from_millis(250)).await;
        }
        success(
            db.psql().stdin(
                fs::File::open(
                    Path::new(ROOT).join("connectors/postgres/static/chinook-postgres.sql"),
                )
                .unwrap(),
            ),
        );
        // 128 names occupy 4,097 bytes as compact JSON. Moving one row
        // right adds a byte. 1,000 names occupy exactly 32 KiB.
        success(db.psql().args([
            "-c",
            r#"ALTER TABLE "Track" ALTER COLUMN "Name" TYPE text;
        UPDATE "Track" SET "Name" = repeat('é',10) || repeat('x',CASE "TrackId"
          WHEN 129 THEN 1 WHEN 1000 THEN 766 WHEN 1001 THEN 1
          WHEN 1002 THEN 32735 WHEN 1003 THEN 32736 ELSE 0 END);
        UPDATE "Track" SET "Name" = repeat('a',"TrackId"-1003) WHERE "TrackId" IN (1004,1005);
        ANALYZE;"#,
        ]));
        db
    }
    fn psql(&self) -> Command {
        let mut c = Command::new("docker");
        c.args([
            "exec",
            "-i",
            &self.0,
            "psql",
            "-XqAt",
            "-v",
            "ON_ERROR_STOP=1",
            "-U",
            "postgres",
        ]);
        c
    }
    fn number(&self, sql: &str) -> i64 {
        success(self.psql().args(["-c", sql]))
            .trim()
            .parse()
            .unwrap()
    }
    fn pinned(&self) -> i64 {
        self.number(
            "SELECT count(*) FROM pg_stat_activity WHERE application_name='mokeql_working_set'",
        )
    }
    fn space(&self) -> i64 {
        self.number("SELECT coalesce(sum(size),0) FROM pg_ls_dir('base/'||(SELECT oid FROM pg_database WHERE datname=current_database())) f, LATERAL pg_stat_file('base/'||(SELECT oid FROM pg_database WHERE datname=current_database())||'/'||f,true) WHERE f ~ '^t[0-9]+_'")
    }
    fn cleared(&self) -> u128 {
        let start = Instant::now();
        while self.pinned() != 0 {
            assert!(start.elapsed().as_secs() < 10, "leases not reclaimed");
        }
        start.elapsed().as_millis()
    }
}

struct Lab {
    dir: tempfile::TempDir,
    db: Database,
    key: String,
    password: String,
}
impl Lab {
    async fn start() -> Self {
        let password = uuid::Uuid::new_v4().simple().to_string();
        let db = Database::new(&password).await;
        let dir = tempfile::Builder::new()
            .permissions(std::os::unix::fs::PermissionsExt::from_mode(0o700))
            .tempdir()
            .unwrap();
        Self {
            dir,
            db,
            key: uuid::Uuid::new_v4().simple().to_string(),
            password,
        }
    }
    async fn connector(&self, config: &Value) -> Process {
        let path = Path::new(ROOT).join("connectors/postgres");
        let mut cmd = pinned("4-5", &path.join("target/release/mokeql-postgres"));
        cmd.args([
            "serve",
            "--host",
            "127.0.0.1",
            "--port",
            "18080",
            "--configuration",
        ])
        .arg(path.join("static/postgres/v5-configuration"))
        .env("MOKEQL_LEASE_DIR", self.dir.path())
        .env("MOKEQL_LEASE_LIMITS", config.to_string())
        .env(
            "CONNECTION_URI",
            format!(
                "postgresql://postgres:{}@127.0.0.1:64002/postgres",
                self.password
            ),
        );
        Process::start(&mut cmd, &format!("{NDC}/capabilities")).await
    }
    async fn engine(&self, config: &Value, mode: &str) -> Process {
        let mut cmd = pinned("0-1", &std::env::current_exe().unwrap());
        cmd.args([
            "--ignored",
            "--exact",
            "sizing::host::listen",
            "--nocapture",
        ])
        .stdin(Stdio::piped())
        .current_dir(self.dir.path())
        .env("E_KEY", &self.key)
        .env("E_MODE", mode)
        .env("E_CONFIG", config.to_string());
        Process::start(&mut cmd, &format!("{ENGINE}/health")).await
    }
}

#[tokio::test]
#[ignore = "requires an isolated sandbox, release engine and vendored connector"]
async fn measure_limits() {
    println!("E {} seed={SEED}", latency_harness::now());
    let lab = Lab::start().await;
    let mut connector = lab.connector(&leases()).await;
    probes::check(&lab).await;
    shapes::run(&lab).await;
    for temp in [false, true] {
        host::expiry(&lab, temp).await;
    }
    connector.check();
    drop(connector);
    probes::connector(&lab).await;
    // Only emitted after all at-limit successes, one-over refusals and
    // post-refusal reads have passed.
    println!("
| Scope | Last success | Refusal |
|---|---|---|
| Page | 1, omitted → 100, 1,000 | 0 and 1,001 PAGE_SIZE |
| Set | 1,000 rows and 32,768 B together | +1 row or +1 B TOO_LARGE |
| Principal | 3 slots, 1,001 rows, 32,782 B | each +1 QUOTA |
| Node | 16 and 64 MiB filled until refusal | next set CAPACITY |
| Spill | 4,097 B memory, 4,098 B leased | unpaired +1 B TEMP_UNSUPPORTED |
| Engine leases | 8 under 64 MiB | ninth CAPACITY |
| Connector | 2 leases, 128 rows, 4,097 B, totals 256 rows and 8,194 B tested independently | each +1 CAPACITY |
| Idle | 899 s twice | 900 s −32602 |
| Lease | 2 s three times | 3.1 s on 3 s TTL −32602 |
| Revocation and reload | handle and continuation | both −32602 |");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "isolated single-node pairs"]
async fn measure_pairs() {
    println!("E {} seed={SEED}", latency_harness::now());
    let lab = Lab::start().await;
    let mut connector = lab.connector(&leases()).await;
    pairs::run(&lab, &traffic::Mix::new()).await;
    connector.check();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "isolated single-node connection and load screen"]
async fn measure_connections() {
    println!("E {} seed={SEED}", latency_harness::now());
    let lab = Lab::start().await;
    let mut connector = lab.connector(&leases()).await;
    connections::run(&lab, &traffic::Mix::new()).await;
    connector.check();
}

fn token(key: &str, sub: &str, role: &str, mut claims: Value) -> String {
    claims["x-mokeql-allowed-roles"] = json!([role]);
    claims["x-mokeql-default-role"] = json!(role);
    jsonwebtoken::encode(
        &jsonwebtoken::Header::default(),
        &json!({"sub":sub,"iss":"sizing","exp":4_102_444_800_u64,"claims":claims}),
        &jsonwebtoken::EncodingKey::from_secret(key.as_bytes()),
    )
    .unwrap()
}

fn holder_token(key: &str, id: usize) -> String {
    token(key, &format!("holder-{id}"), "holder", json!({}))
}

fn names(n: usize, offset: usize) -> Value {
    json!({"tool":"query_tracks","arguments":{"fields":["Name"],"limit":n,"offset":offset,
        "order_by":[{"field":"TrackId_opendd","direction":"asc"}]}})
}

struct User {
    http: Client,
    jwt: String,
}
impl User {
    fn new(key: &str, id: usize) -> Self {
        Self {
            http: client(),
            jwt: holder_token(key, id),
        }
    }
    async fn rpc(&self, method: &str, params: Value) -> (Value, u64) {
        let req = self
            .http
            .post(format!("{ENGINE}/mcp"))
            .bearer_auth(&self.jwt)
            .json(&json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}))
            .build()
            .unwrap();
        let start = Instant::now();
        let r = self.http.execute(req).await.unwrap();
        assert_eq!(r.status(), 200);
        assert_eq!(r.headers()["cache-control"], "private, no-store");
        let body = r.bytes().await.unwrap();
        let elapsed = ns(start);
        (serde_json::from_slice(&body).unwrap(), elapsed)
    }
    async fn create(&self, mut args: Value, size: Option<usize>) -> (Value, u64) {
        if let Some(n) = size {
            args["pageSize"] = json!(n);
        }
        self.rpc(
            "tools/call",
            json!({"name":"create_working_set","arguments":args}),
        )
        .await
    }
    async fn save(&self, args: Value, size: Option<usize>) -> Value {
        let (reply, _) = self.create(args, size).await;
        handle(&reply)
    }
    async fn refusal(&self, args: Value, size: Option<usize>, code: &str) {
        let (reply, _) = self.create(args, size).await;
        refused(&reply, code);
    }
    async fn read(&self, uri: &Value) -> (Value, u64) {
        self.rpc("resources/read", json!({"uri":uri})).await
    }
    async fn page(&self, uri: &Value) -> Value {
        page(&self.read(uri).await.0)
    }
    async fn drop_set(&self, uri: &Value) -> u64 {
        let (reply, time) = self
            .rpc(
                "tools/call",
                json!({"name":"drop_working_set","arguments":{"uri":uri}}),
            )
            .await;
        assert_eq!(reply["result"]["structuredContent"]["dropped"], true);
        time
    }
}
fn handle(reply: &Value) -> Value {
    let uri = &reply["result"]["structuredContent"]["uri"];
    assert!(
        uri.is_string(),
        "create refused: {}",
        reply["result"]["content"][0]["text"]
    );
    uri.clone()
}
fn page(reply: &Value) -> Value {
    serde_json::from_str(
        reply["result"]["contents"][0]["text"]
            .as_str()
            .expect("page refused"),
    )
    .unwrap()
}
fn refused(reply: &Value, code: &str) {
    let result = &reply["result"];
    assert_eq!(result["isError"], true);
    assert!(result.get("structuredContent").is_none());
    assert_eq!(result["content"].as_array().unwrap().len(), 1);
    assert_eq!(
        result["content"][0]["text"]
            .as_str()
            .unwrap()
            .split_whitespace()
            .next()
            .unwrap(),
        format!("WORKING_SET_{code}")
    );
}
fn ns(start: Instant) -> u64 {
    start.elapsed().as_nanos().try_into().unwrap()
}

struct Reading {
    rss: u64,
    heap: u64,
    peak: u64,
    sockets: u64,
}
impl Lab {
    fn sample(&self, engine: &mut Process, command: &str) -> Reading {
        use std::io::Write as _;
        let file = self.dir.path().join("sample");
        assert!(!file.exists());
        let mem = memory::read(engine.0.id(), 0.).unwrap();
        writeln!(engine.0.stdin.as_mut().unwrap(), "{command}").unwrap();
        let at = Instant::now();
        while !file.exists() {
            engine.check();
            assert!(at.elapsed().as_secs() < 10);
            std::thread::sleep(Duration::from_millis(1));
        }
        let text = fs::read_to_string(&file).unwrap();
        fs::remove_file(file).unwrap();
        let (heap, peak) = text.split_once(' ').unwrap();
        Reading {
            rss: mem.rss_bytes,
            heap: heap.parse().unwrap(),
            peak: peak.parse().unwrap(),
            sockets: mem.tcp.unwrap().mem_bytes,
        }
    }
}
fn high_water(process: &Process) -> u64 {
    let status = fs::read_to_string(format!("/proc/{}/status", process.0.id())).unwrap();
    status
        .lines()
        .find(|line| line.starts_with("VmHWM:"))
        .unwrap()
        .split_whitespace()
        .nth(1)
        .unwrap()
        .parse::<u64>()
        .unwrap()
        * 1024
}

impl Lab {
    async fn stock(&self, arm: &str) -> Process {
        let dir = self.dir.path();
        fs::write(
            dir.join("graph.json"),
            host::graph(&Value::Null).to_string(),
        )
        .unwrap();
        fs::write(dir.join("auth"), host::auth(&self.key).to_string()).unwrap();
        let name = if arm == "head" { "candidate" } else { "base" };
        let mut cmd = pinned("0-1", &Path::new(ROOT).join("target").join(name));
        cmd.current_dir(dir).args([
            "--host",
            "127.0.0.1",
            "--port",
            "13000",
            "--metadata-path",
            "graph.json",
            "--authn-config-path",
            "auth",
        ]);
        Process::start(&mut cmd, &format!("{ENGINE}/health")).await
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "isolated refusal pairs"]
async fn measure_boundaries() {
    println!("E {} seed={SEED}", latency_harness::now());
    let lab = Lab::start().await;
    probes::boundaries(&lab, &traffic::Mix::new()).await;
}
