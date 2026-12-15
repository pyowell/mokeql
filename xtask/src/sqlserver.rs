//! Opt-in connector verification in a disposable Linux boat sandbox.
use std::fs::{self, File};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const WORKSPACE: &str = "connectors/sqlserver";
const IMAGE: &str = "mcr.microsoft.com/mssql/server:2022-CU18-ubuntu-22.04";

pub(super) fn run() -> Result<(), String> {
    for args in [
        &["fmt", "--all", "--", "--check"][..],
        &[
            "clippy",
            "--locked",
            "--workspace",
            "--all-targets",
            "--",
            "-D",
            "warnings",
        ],
        &["build", "--locked", "--workspace"],
    ] {
        check(connector_cargo().args(args))?;
    }
    super::run("cargo", &["build", "--locked", "--bin", "mokeql"])?;

    let database = Database::start().map_err(|e| format!("SQL Server infrastructure: {e}"))?;
    database.load_chinook()?;
    check(
        connector_cargo()
            .args(["test", "--locked", "--workspace"])
            .env("MOKEQL_TEST_SQLSERVER_PASSWORD", &database.password)
            .env("MOKEQL_TEST_SQLSERVER_URI", format!(
                "Server=localhost,64003;Uid=SA;Database=Chinook;Pwd={};TrustServerCertificate=true",
                database.password
            )),
    )
}

fn connector_cargo() -> Command {
    let mut cargo = Command::new("cargo");
    // Let rustup select the connector's toolchain instead of inheriting the engine's.
    cargo.current_dir(WORKSPACE).env_remove("RUSTUP_TOOLCHAIN");
    cargo
}

fn check(command: &mut Command) -> Result<(), String> {
    let status = super::run_to_end(command)?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("{} ({status})", super::describe(command)))
    }
}

struct Database {
    id: String,
    password: String,
}

impl Database {
    fn start() -> Result<Self, String> {
        let nonce =
            fs::read_to_string("/proc/sys/kernel/random/uuid").map_err(|e| e.to_string())?;
        let password = format!("Aa1!{}", nonce.trim());
        let output = Command::new("docker")
            .args([
                "run",
                "--detach",
                "--rm",
                "--publish",
                "127.0.0.1:64003:1433",
                "--env",
                "ACCEPT_EULA=Y",
                "--env",
                "MSSQL_PID=Developer",
                "--env",
                "MSSQL_SA_PASSWORD",
                IMAGE,
            ])
            .env("MSSQL_SA_PASSWORD", &password)
            .stderr(Stdio::inherit())
            .output()
            .map_err(|e| e.to_string())?;
        if !output.status.success() {
            return Err(format!("docker run failed ({})", output.status));
        }
        let database = Self {
            id: String::from_utf8_lossy(&output.stdout).trim().to_owned(),
            password,
        };
        let deadline = Instant::now() + Duration::from_secs(120);
        while !database
            .sqlcmd()
            .args(["-l", "2", "-Q", "SELECT 1"])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map_err(|e| e.to_string())?
            .success()
        {
            if Instant::now() >= deadline {
                return Err("database did not become ready".into());
            }
            std::thread::sleep(Duration::from_secs(1));
        }
        Ok(database)
    }

    fn sqlcmd(&self) -> Command {
        let mut command = Command::new("docker");
        command
            .args(["exec", "--env", "SQLCMDPASSWORD", "-i", &self.id])
            .args([
                "/opt/mssql-tools18/bin/sqlcmd",
                "-b",
                "-C",
                "-S",
                "localhost",
                "-U",
                "sa",
            ])
            .env("SQLCMDPASSWORD", &self.password)
            .stdout(Stdio::null());
        command
    }

    fn load_chinook(&self) -> Result<(), String> {
        let fixture = File::open("connectors/sqlserver/static/chinook-sqlserver.sql")
            .map_err(|e| e.to_string())?;
        let status = self
            .sqlcmd()
            .args(["-f", "65001"])
            .stdin(fixture)
            .status()
            .map_err(|e| e.to_string())?;
        if status.success() {
            Ok(())
        } else {
            Err(format!("Chinook setup failed ({status})"))
        }
    }
}

impl Drop for Database {
    fn drop(&mut self) {
        if !Command::new("docker")
            .args(["rm", "-f", &self.id])
            .stdout(Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
        {
            eprintln!("SQL Server container cleanup failed");
        }
    }
}
