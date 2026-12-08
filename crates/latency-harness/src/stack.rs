//! Starting and stopping what `bench` measures: the containers of a Docker
//! Compose file, processes of the release build (connectors), and the
//! engine, each pinned with `taskset`. Linux only; everything started is
//! stopped when [`Running`] is dropped, also on failure.

use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, bail, ensure};

use crate::workload::{Compose, Engine, Process};

/// The Compose project name, so `down` removes only what `bench` started.
const COMPOSE_PROJECT: &str = "mokeql-bench";
const READY_TIMEOUT: Duration = Duration::from_secs(180);
const DOCKER_TIMEOUT: Duration = Duration::from_secs(120);
/// Where every engine `bench` starts exports its spans: the OTLP receiver of a
/// run with stages listens there, and otherwise nothing does (the port is
/// the OTLP default, so this changes nothing for a run without stages).
pub const OTLP_RECEIVER: &str = "127.0.0.1:4317";

/// The CPU lists given to `taskset`: core 0 for an engine on one core, the
/// rest for everything else.
#[derive(Debug, Clone)]
pub struct Cpus {
    pub all: String,
    pub engine_one: String,
    pub others: String,
}

impl Cpus {
    /// From the number of cores this process may use (at least 2: one for
    /// the engine, one for the rest). Assumes they are numbered from 0, as on
    /// a sandbox.
    pub fn new(count: usize) -> anyhow::Result<Self> {
        ensure!(
            count >= 2,
            "bench needs at least 2 cores (one for the engine), found {count}"
        );
        let last = count - 1;
        Ok(Self {
            all: format!("0-{last}"),
            engine_one: "0".into(),
            others: if last == 1 {
                "1".into()
            } else {
                format!("1-{last}")
            },
        })
    }
}

/// Everything started so far, stopped (processes killed, containers removed)
/// on drop, in reverse order.
pub struct Running {
    root: PathBuf,
    logs: PathBuf,
    compose: Option<PathBuf>,
    processes: Vec<(String, Child)>,
}

impl Running {
    pub fn new(root: &Path, logs: &Path) -> Self {
        Self {
            root: root.to_path_buf(),
            logs: logs.to_path_buf(),
            compose: None,
            processes: Vec::new(),
        }
    }

    /// `docker compose up --wait` of the services, then pins their
    /// containers to `cpus` and waits for the ready URLs.
    pub fn compose_up(&mut self, compose: &Compose, cpus: &str) -> anyhow::Result<()> {
        wait_for_docker()?;
        let file = self.root.join(&compose.file);
        // Set before `up`, so a failed `up` is still taken down.
        self.compose = Some(file.clone());
        let mut up = compose_command(&file);
        up.args(["up", "--detach", "--wait", "--quiet-pull"])
            .args(&compose.services);
        run_logged(up, &self.logs.join("compose-up.log"), "docker compose up")?;
        let ids = output(compose_command(&file).args(["ps", "--quiet"]))?;
        for id in ids.split_whitespace() {
            let mut update = Command::new("docker");
            update.args(["update", "--cpuset-cpus", cpus, id]);
            run_logged(
                update,
                &self.logs.join("docker-update.log"),
                "docker update",
            )?;
        }
        for url in &compose.ready {
            wait_ready(url, None)?;
        }
        Ok(())
    }

    /// Starts a process of the release build pinned to `cpus` and waits for
    /// its ready URL.
    pub fn start_process(
        &mut self,
        process: &Process,
        bin_dir: &Path,
        cpus: &str,
    ) -> anyhow::Result<()> {
        let mut command = pinned(cpus, &bin_dir.join(&process.program));
        command.args(&process.args).envs(&process.env);
        self.spawn(&process.name, command)?;
        self.wait_ready_of(&process.name, &process.ready)
    }

    /// Starts the engine pinned to `cpus` on `metadata` and waits for
    /// `/health`; [`Running::stop`] with the same `name` stops it.
    pub fn start_engine(
        &mut self,
        name: &str,
        engine: &Engine,
        metadata: &Path,
        bin_dir: &Path,
        cpus: &str,
    ) -> anyhow::Result<()> {
        let mut command = pinned(cpus, &engine_binary(bin_dir));
        command
            .arg("--metadata-path")
            .arg(metadata)
            .arg("--authn-config-path")
            .arg(self.root.join(&engine.authn_config))
            .arg("--port")
            .arg(engine.port.to_string())
            .arg("--otlp-endpoint")
            .arg(format!("http://{OTLP_RECEIVER}"))
            .args(&engine.args)
            .envs(&engine.env);
        self.spawn(name, command)?;
        self.wait_ready_of(name, &format!("http://localhost:{}/health", engine.port))
    }

    /// The process id of the process called `name`.
    pub fn pid(&self, name: &str) -> Option<u32> {
        self.processes
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, child)| child.id())
    }

    /// Kills the process called `name` and waits for it to exit.
    pub fn stop(&mut self, name: &str) {
        if let Some(index) = self.processes.iter().position(|(n, _)| n == name) {
            let (_, mut child) = self.processes.remove(index);
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    fn spawn(&mut self, name: &str, mut command: Command) -> anyhow::Result<()> {
        let log = self.logs.join(format!("{name}.log"));
        let out =
            File::create(&log).with_context(|| format!("could not create {}", log.display()))?;
        command
            .current_dir(&self.root)
            .stdin(Stdio::null())
            .stdout(out.try_clone()?)
            .stderr(out);
        let child = command
            .spawn()
            .with_context(|| format!("could not start {name}: {command:?}"))?;
        self.processes.push((name.to_string(), child));
        Ok(())
    }

    fn wait_ready_of(&mut self, name: &str, url: &str) -> anyhow::Result<()> {
        let child = self
            .processes
            .iter_mut()
            .find(|(n, _)| n == name)
            .map(|(_, c)| c);
        wait_ready(url, child).with_context(|| {
            format!(
                "{name} did not get ready; its log, {}, ends with:\n{}",
                self.logs.join(format!("{name}.log")).display(),
                tail(&self.logs.join(format!("{name}.log")), 30)
            )
        })
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        while let Some((_, mut child)) = self.processes.pop() {
            let _ = child.kill();
            let _ = child.wait();
        }
        if let Some(file) = self.compose.take() {
            let _ = compose_command(&file)
                .args(["down", "--volumes", "--remove-orphans"])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }
}

/// The engine binary in `bin_dir`: `mokeql`, or `engine` in a build from
/// before the rename (#73), such as the upstream base an `upstream` variant
/// measures. Without either, `mokeql`, so the error names the current one.
pub fn engine_binary(bin_dir: &Path) -> PathBuf {
    let mokeql = bin_dir.join("mokeql");
    let engine = bin_dir.join("engine");
    if !mokeql.is_file() && engine.is_file() {
        engine
    } else {
        mokeql
    }
}

/// A command run under `taskset -c <cpus>`.
pub fn pinned(cpus: &str, program: &Path) -> Command {
    let mut command = Command::new("taskset");
    command.arg("--cpu-list").arg(cpus).arg(program);
    command
}

fn compose_command(file: &Path) -> Command {
    let mut command = Command::new("docker");
    command
        .args(["compose", "--project-name", COMPOSE_PROJECT, "--file"])
        .arg(file);
    command
}

fn wait_for_docker() -> anyhow::Result<()> {
    let started = Instant::now();
    loop {
        let ok = Command::new("docker")
            .arg("info")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        if ok {
            return Ok(());
        }
        ensure!(
            started.elapsed() < DOCKER_TIMEOUT,
            "docker is not answering (docker info)"
        );
        std::thread::sleep(Duration::from_secs(1));
    }
}

/// Runs `command` to the end with its output in `log`; on failure, the
/// error carries the log's last lines.
fn run_logged(mut command: Command, log: &Path, what: &str) -> anyhow::Result<()> {
    let out = File::options()
        .create(true)
        .append(true)
        .open(log)
        .with_context(|| format!("could not open {}", log.display()))?;
    let status = command
        .stdin(Stdio::null())
        .stdout(out.try_clone()?)
        .stderr(out)
        .status()
        .with_context(|| format!("could not run {what}"))?;
    if !status.success() {
        bail!(
            "{what} failed ({status}); {} ends with:\n{}",
            log.display(),
            tail(log, 30)
        );
    }
    Ok(())
}

fn output(command: &mut Command) -> anyhow::Result<String> {
    let out = command
        .stderr(Stdio::inherit())
        .output()
        .with_context(|| format!("could not run {command:?}"))?;
    ensure!(out.status.success(), "{command:?} failed ({})", out.status);
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Waits until `url` answers a GET with 2xx, failing early if `child` exits.
fn wait_ready(url: &str, mut child: Option<&mut Child>) -> anyhow::Result<()> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(2))
        .build()?;
    let started = Instant::now();
    loop {
        if let Some(child) = child.as_deref_mut()
            && let Some(status) = child.try_wait()?
        {
            bail!("it exited ({status}) before {url} answered");
        }
        let ok = runtime.block_on(async {
            client
                .get(url)
                .send()
                .await
                .is_ok_and(|r| r.status().is_success())
        });
        if ok {
            return Ok(());
        }
        ensure!(
            started.elapsed() < READY_TIMEOUT,
            "{url} did not answer within {} s",
            READY_TIMEOUT.as_secs()
        );
        std::thread::sleep(Duration::from_millis(250));
    }
}

/// The last `lines` lines of a log file.
pub fn tail(path: &Path, lines: usize) -> String {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    let all: Vec<&str> = text.lines().collect();
    all[all.len().saturating_sub(lines)..].join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_lists_keep_core_0_for_the_engine() {
        let cpus = Cpus::new(8).unwrap();
        assert_eq!(
            (
                cpus.all.as_str(),
                cpus.engine_one.as_str(),
                cpus.others.as_str()
            ),
            ("0-7", "0", "1-7")
        );
        let cpus = Cpus::new(2).unwrap();
        assert_eq!((cpus.all.as_str(), cpus.others.as_str()), ("0-1", "1"));
        assert!(Cpus::new(1).is_err());
    }

    #[test]
    fn engine_binary_falls_back_to_the_name_before_the_rename() {
        let name = format!("latency-harness-bin-{}", std::process::id());
        let dir = std::env::temp_dir().join(name);
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(engine_binary(&dir), dir.join("mokeql"));
        std::fs::write(dir.join("engine"), "").unwrap();
        assert_eq!(engine_binary(&dir), dir.join("engine"));
        std::fs::write(dir.join("mokeql"), "").unwrap();
        assert_eq!(engine_binary(&dir), dir.join("mokeql"));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
