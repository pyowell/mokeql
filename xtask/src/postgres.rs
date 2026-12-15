//! Single-node Postgres qualification on a disposable Linux boat runner.
use std::fs::{self, File};
use std::io::{self, Error};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

const LIMITS: &str =
    r#"{"leases":2,"rows":12,"bytes":128,"total_rows":13,"total_bytes":160,"seconds":4}"#;

pub fn run() -> Result<(), String> {
    qualify().map_err(|err| format!("Postgres qualification: {err}"))
}

fn checked(command: &mut Command) -> io::Result<()> {
    let status = command.status()?;
    if !status.success() {
        let kind = if status.code().is_none() {
            "infrastructure failure"
        } else {
            "command failed"
        };
        return Err(Error::other(format!(
            "{kind}: {} ({status})",
            super::describe(command)
        )));
    }
    Ok(())
}

fn capture(command: &mut Command) -> io::Result<String> {
    let output = command.stderr(Stdio::inherit()).output()?;
    if !output.status.success() {
        return Err(Error::other(format!(
            "{} failed ({})",
            super::describe(command),
            output.status
        )));
    }
    String::from_utf8(output.stdout).map_err(Error::other)
}

fn ready(command: &mut Command) -> io::Result<()> {
    for _ in 0..120 {
        if command
            .stderr(Stdio::null())
            .stdout(Stdio::null())
            .status()?
            .success()
        {
            return Ok(());
        }
        std::thread::sleep(Duration::from_secs(1));
    }
    Err(Error::other(
        "qualification infrastructure did not become ready",
    ))
}

struct Sandbox {
    dir: PathBuf,
    containers: Vec<String>,
    servers: Vec<Child>,
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        for child in &mut self.servers {
            let _ = child.kill();
            let _ = child.wait();
        }
        for id in self.containers.iter().rev() {
            let _ = Command::new("docker")
                .args(["rm", "-f", id])
                .stdout(Stdio::null())
                .status();
        }
        let _ = fs::remove_dir_all(&self.dir);
    }
}

impl Sandbox {
    fn container(&mut self, command: &mut Command) -> io::Result<()> {
        self.containers.push(capture(command)?.trim().to_owned());
        Ok(())
    }

    fn server(
        &mut self,
        binary: &Path,
        metadata: &Path,
        uri: &str,
        port: &str,
        leases: bool,
    ) -> io::Result<()> {
        let log = File::create(self.dir.join(port))?;
        let mut command = Command::new(binary);
        command
            .args([
                "serve",
                "--host",
                "127.0.0.1",
                "--port",
                port,
                "--configuration",
            ])
            .arg(metadata)
            .env("CONNECTION_URI", uri)
            .env_remove("MOKEQL_LEASE_LIMITS")
            .env_remove("MOKEQL_LEASE_DIR")
            .stdout(log.try_clone()?)
            .stderr(log);
        if leases {
            command
                .env("MOKEQL_LEASE_DIR", &self.dir)
                .env("MOKEQL_LEASE_LIMITS", LIMITS);
        }
        self.servers.push(command.spawn()?);
        Ok(())
    }
}

fn qualify() -> io::Result<()> {
    let root = fs::canonicalize("connectors/postgres")?;
    let password = capture(Command::new("openssl").args(["rand", "-hex", "24"]))?;
    let password = password.trim();
    let uri = format!("postgresql://postgres:{password}@127.0.0.1:64002/postgres");
    let mut sandbox = Sandbox {
        dir: PathBuf::from(capture(Command::new("mktemp").arg("-d"))?.trim()),
        containers: vec![],
        servers: vec![],
    };
    sandbox.container(
        Command::new("docker")
            .args([
                "run",
                "-d",
                "--name",
                "mokeql-pg",
                "-p",
                "127.0.0.1:64002:5432",
                "-e",
                "POSTGRES_PASSWORD",
                "postgis/postgis:16-3.4",
                "-F",
                "-N",
                "1000",
            ])
            .env("POSTGRES_PASSWORD", password),
    )?;
    ready(Command::new("docker").args([
        "exec",
        "mokeql-pg",
        "pg_isready",
        "-h",
        "127.0.0.1",
        "-U",
        "postgres",
    ]))?;
    for fixture in [
        "empty-database",
        "chinook-postgres",
        "composite-types-simple",
        "composite-types-comments",
        "composite-types-complex",
        "custom-tables",
        "domain-types",
        "enum-types",
        "institution",
        "copy-chinook",
    ] {
        checked(
            Command::new("docker")
                .args([
                    "exec",
                    "-i",
                    "mokeql-pg",
                    "psql",
                    "-Xq",
                    "-v",
                    "ON_ERROR_STOP=1",
                    "-U",
                    "postgres",
                ])
                .stdin(File::open(root.join(format!("static/{fixture}.sql")))?)
                .stdout(Stdio::null()),
        )?;
    }

    // Let rustup select the nested workspace's own toolchain.
    for args in [
        "fmt --all --check",
        "clippy --workspace --all-targets --features postgres --locked -- -D warnings",
        "build --workspace --locked",
        "nextest run --workspace --locked --features postgres --no-fail-fast",
        "test --workspace --locked --doc",
    ] {
        checked(
            Command::new("cargo")
                .args(args.split_whitespace())
                .current_dir(&root)
                .env_remove("RUSTUP_TOOLCHAIN")
                .env_remove("CARGO_TARGET_DIR")
                .env("CARGO_PROFILE_DEV_DEBUG", "0")
                .env("PGPASSWORD", password),
        )?;
    }
    let metadata = root.join("static/postgres/v5-configuration");
    let binary = root.join("target/debug/mokeql-postgres");
    let compose = fs::read_to_string("docker-compose.yaml")?;
    let repository = compose
        .split_once("\n  postgres_connector:\n    image: ")
        .and_then(|(_, tail)| tail.lines().next())
        .and_then(|image| image.rsplit_once(':').map(|(repo, _)| repo))
        .ok_or_else(|| Error::other("missing stock control"))?;
    // Use the v3.1.1 manifest list even when Compose tracks a moving tag.
    let image = format!(
        "{repository}@sha256:7a992a6d8752fbb963962528b60ee4d4de301da43106699f42d9f7d544482869"
    );
    sandbox.container(
        Command::new("docker")
            .args([
                "run",
                "-d",
                "--network",
                "host",
                "-e",
                "CONNECTION_URI",
                "-v",
            ])
            .arg(format!("{}:/etc/connector:ro", metadata.display()))
            .args([
                &image,
                "serve",
                "--port",
                "8082",
                "--configuration",
                "/etc/connector",
            ])
            .env("CONNECTION_URI", &uri),
    )?;
    sandbox.server(&binary, &metadata, &uri, "8083", false)?;
    sandbox.server(&binary, &metadata, &uri, "8084", true)?;
    let mut stock = None;
    for port in [8082, 8083, 8084] {
        let base = format!("http://127.0.0.1:{port}");
        ready(Command::new("curl").args([
            "-fsS",
            "--max-time",
            "2",
            &format!("{base}/capabilities"),
        ]))?;
        let response = capture(Command::new("curl").current_dir(&root).args([
            "-fsS",
            "-H",
            "content-type: application/json",
            "--data-binary",
            "@crates/tests/tests-common/goldenfiles/select_by_pk.json",
            &format!("{base}/query"),
        ]))?;
        if *stock.get_or_insert_with(|| response.clone()) != response {
            return Err(Error::other("ordinary query differs from stock"));
        }
    }
    checked(
        Command::new("cargo")
            .args([
                "test",
                "--locked",
                "-p",
                "engine",
                "--features",
                "postgres-leases",
                "--lib",
                "owner::store::tests::postgres::",
                "--",
                "--test-threads=1",
            ])
            .env("CARGO_PROFILE_DEV_DEBUG", "0")
            .env("MOKEQL_TEST_BINARY", binary)
            .env("MOKEQL_TEST_METADATA", metadata)
            .env("CONNECTION_URI", uri)
            .env("MOKEQL_LEASE_LIMITS", LIMITS)
            .env("MOKEQL_LEASE_DIR", &sandbox.dir),
    )?;
    for port in ["8083", "8084"] {
        let metrics = capture(
            Command::new("curl").args(["-fsS", &format!("http://127.0.0.1:{port}/metrics")]),
        )?;
        let log = fs::read_to_string(sandbox.dir.join(port))?;
        for sensitive in [
            password,
            "postgres://",
            "postgresql://",
            "mokeql_rows",
            "private-row-sentinel",
        ] {
            if log.contains(sensitive) || metrics.contains(sensitive) {
                return Err(Error::other("sensitive material in telemetry"));
            }
        }
    }
    Ok(())
}
