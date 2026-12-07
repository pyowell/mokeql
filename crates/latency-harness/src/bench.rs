//! `bench`: start the workload's stack, run every profile `repeat` times
//! back to back, stop the stack, and gather one [`Report`].
//!
//! For each profile the engine is started afresh on its cores, and each run
//! is a child `latency-harness run` pinned off core 0, so the client never
//! competes with an engine pinned to core 0.

use std::path::{Path, PathBuf};

use anyhow::{Context, ensure};

use crate::metadata;
use crate::report::{Machine, ProfileReport, Report, Stamp, WorkloadInfo};
use crate::stack::{Cpus, Running, pinned};
use crate::workload::{Cores, Workload};

pub struct BenchArgs {
    pub workload: PathBuf,
    /// The repository root: workload paths are relative to it.
    pub root: PathBuf,
    /// Where the release binaries are (`engine`, connectors, this harness).
    pub bin_dir: PathBuf,
    pub out: PathBuf,
    pub repeat: usize,
}

pub fn bench(args: &BenchArgs) -> anyhow::Result<Report> {
    ensure!(args.repeat > 0, "--repeat must be at least 1");
    let workload_file = std::path::absolute(&args.workload)?;
    let root = std::path::absolute(&args.root)?;
    let bin_dir = std::path::absolute(&args.bin_dir)?;
    let workload = Workload::read(&workload_file)?;
    let stack = workload.stack.as_ref().with_context(|| {
        format!(
            "workload {} has no stack to start; use `run` against a running engine",
            workload.name
        )
    })?;
    let started_at = crate::now();
    let machine = Machine::detect();
    let cpus = Cpus::new(machine.cpus)?;
    let logs = logs_dir(&std::path::absolute(&args.out)?);
    std::fs::create_dir_all(&logs)
        .with_context(|| format!("could not create {}", logs.display()))?;

    let metadata_path = logs.join("metadata.json");
    let inputs = stack
        .engine
        .metadata
        .iter()
        .map(|path| read_json(&root.join(path)))
        .collect::<anyhow::Result<Vec<_>>>()?;
    std::fs::write(
        &metadata_path,
        serde_json::to_vec_pretty(&metadata::compose(&inputs)?)?,
    )?;

    let mut running = Running::new(&root, &logs);
    if let Some(compose) = &stack.compose {
        crate::say(&format!("starting {}", compose.services.join(", ")));
        running.compose_up(compose, &cpus.others)?;
    }
    for process in &stack.processes {
        crate::say(&format!("starting {}", process.name));
        running.start_process(process, &bin_dir, &cpus.others)?;
    }

    let harness = std::env::current_exe()?;
    let url = format!("http://localhost:{}", stack.engine.port);
    let mut profiles = Vec::new();
    for profile in &workload.profiles {
        let engine_cpus = match profile.engine_cores {
            Cores::One => &cpus.engine_one,
            Cores::All => &cpus.all,
        };
        let engine = format!("engine-{}", profile.name);
        crate::say(&format!("starting the engine on cpus {engine_cpus}"));
        running.start_engine(
            &engine,
            &stack.engine,
            &metadata_path,
            &bin_dir,
            engine_cpus,
        )?;
        let mut runs = Vec::new();
        for n in 1..=args.repeat {
            crate::say(&format!(
                "profile {}, run {n} of {}: concurrency {}",
                profile.name, args.repeat, profile.concurrency
            ));
            let out = logs.join(format!("{}-run{n}.json", profile.name));
            // A run with errors exits 1 but still writes its report.
            let _ = std::fs::remove_file(&out);
            let mut client = pinned(&cpus.others, &harness);
            client
                .arg("run")
                .arg("--workload")
                .arg(&workload_file)
                .args([
                    "--quiet",
                    "--profile",
                    &profile.name,
                    "--url",
                    &url,
                    "--out",
                ])
                .arg(&out)
                .current_dir(&root);
            let status = client.status().context("could not start the client")?;
            ensure!(
                status.success() || out.is_file(),
                "the client failed ({status})"
            );
            let report: Report = serde_json::from_value(read_json(&out)?)?;
            runs.extend(report.profiles.into_iter().flat_map(|p| p.runs));
        }
        running.stop(&engine);
        let mut report = ProfileReport {
            name: profile.name.clone(),
            concurrency: profile.concurrency,
            engine_cores: Some(profile.engine_cores),
            engine_cpus: Some(engine_cpus.clone()),
            others_cpus: Some(cpus.others.clone()),
            runs,
            spread_pct: None,
        };
        report.compute_spread();
        profiles.push(report);
    }
    drop(running);

    Ok(Report {
        harness: crate::HARNESS.into(),
        workload: WorkloadInfo::new(&workload, &relative(&workload_file, &root)),
        stamp: Stamp::detect(),
        machine,
        started_at,
        finished_at: crate::now(),
        profiles,
    })
}

/// `target/bench/smoke.json` keeps its logs in `target/bench/smoke-logs/`.
fn logs_dir(out: &Path) -> PathBuf {
    let stem = out
        .file_stem()
        .map_or_else(|| "bench".into(), |s| s.to_string_lossy().into_owned());
    out.with_file_name(format!("{stem}-logs"))
}

fn relative(path: &Path, root: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .display()
        .to_string()
}

fn read_json(path: &Path) -> anyhow::Result<serde_json::Value> {
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("could not read {}", path.display()))?;
    serde_json::from_str(&text).with_context(|| format!("{} is not JSON", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn logs_sit_beside_the_result() {
        assert_eq!(
            logs_dir(Path::new("/r/target/bench/smoke.json")),
            Path::new("/r/target/bench/smoke-logs")
        );
        assert_eq!(
            relative(Path::new("/r/a/b.json"), Path::new("/r")),
            "a/b.json"
        );
    }
}
