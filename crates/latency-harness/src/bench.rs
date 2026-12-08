//! `bench`: start the workload's stack, run every profile `repeat` times
//! back to back, stop the stack, and gather one [`Report`].
//!
//! For each profile the engine is started afresh on its cores, and each run
//! is a child `latency-harness run` pinned off core 0, so the client never
//! competes with an engine pinned to core 0.
//!
//! With several `--variant`s (engine builds, or one build with and without
//! stages), each run of a profile runs every variant once, each on an engine
//! started for it, in an order that rotates from one round to the next, so
//! drift on the machine falls on every variant alike.

use std::path::{Path, PathBuf};

use anyhow::{Context, bail, ensure};

use crate::metadata;
use crate::open_loop::Overrides;
use crate::report::{Machine, ProfileReport, Report, Stamp, Variant, WorkloadInfo};
use crate::stack::{Cpus, OTLP_RECEIVER, Running, pinned};
use crate::workload::{Cores, Workload};

pub struct BenchArgs {
    pub workload: PathBuf,
    /// The repository root: workload paths are relative to it.
    pub root: PathBuf,
    /// Where the release binaries are (`mokeql`, connectors, this harness).
    pub bin_dir: PathBuf,
    pub out: PathBuf,
    pub repeat: usize,
    /// The engine builds to compare; empty: the `engine` of `bin_dir` alone.
    pub variants: Vec<Variant>,
    /// Run the open loop once, with these overrides, instead of the profiles.
    pub open_loop: Option<Overrides>,
}

pub fn bench(args: &BenchArgs) -> anyhow::Result<Report> {
    ensure!(args.repeat > 0, "--repeat must be at least 1");
    ensure!(
        args.repeat as u64 <= crate::draw::MAX_RUNS,
        "--repeat must be at most {}: fresh values repeat after that many runs",
        crate::draw::MAX_RUNS
    );
    let workload_file = std::path::absolute(&args.workload)?;
    let root = std::path::absolute(&args.root)?;
    let bin_dir = std::path::absolute(&args.bin_dir)?;
    let workload = Workload::read_in(&workload_file, &root)?;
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
    let mut inputs = stack
        .engine
        .metadata
        .iter()
        .map(|path| read_json(&root.join(path)))
        .collect::<anyhow::Result<Vec<_>>>()?;
    if let Some(synthetic) = &stack.engine.synthetic {
        inputs.push(synthetic.generate()?);
    }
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
    if let Some(overrides) = &args.open_loop {
        let open_loop = workload
            .open_loop
            .as_ref()
            .with_context(|| format!("workload {} has no open_loop", workload.name))?;
        ensure!(args.repeat == 1, "--open-loop runs once: pass --repeat 1");
        ensure!(
            args.variants.len() <= 1,
            "--open-loop measures one engine build"
        );
        let engine_bin = args
            .variants
            .first()
            .map_or_else(|| bin_dir.clone(), |v| PathBuf::from(&v.bin_dir));
        let engine_cpus = match open_loop.engine_cores {
            Cores::One => &cpus.engine_one,
            Cores::All => &cpus.all,
        };
        let name = "engine-open-loop";
        crate::say(&format!("starting the engine on cpus {engine_cpus}"));
        running.start_engine(
            name,
            &stack.engine,
            &metadata_path,
            &engine_bin,
            engine_cpus,
        )?;
        let pid = running.pid(name).context("the engine has no process id")?;
        let out = logs.join("open-loop.json");
        // A run with errors exits 1 but still writes its report.
        let _ = std::fs::remove_file(&out);
        let mut client = pinned(&cpus.others, &harness);
        client
            .arg("run")
            .arg("--workload")
            .arg(&workload_file)
            .args(["--quiet", "--open-loop", "--url", &url, "--engine-pid"])
            .arg(pid.to_string())
            .arg("--out")
            .arg(&out)
            .args(overrides.to_args())
            .current_dir(&root);
        let status = client.status().context("could not start the client")?;
        running.stop(name);
        ensure!(
            status.success() || out.is_file(),
            "the client failed ({status})"
        );
        let report: Report = serde_json::from_value(read_json(&out)?)?;
        drop(running);
        return Ok(Report {
            harness: crate::HARNESS.into(),
            workload: WorkloadInfo::new(&workload, &relative(&workload_file, &root)),
            stamp: Stamp::detect(),
            machine,
            started_at,
            finished_at: crate::now(),
            profiles: Vec::new(),
            open_loop: report.open_loop,
        });
    }
    let labelled = !args.variants.is_empty();
    let variants = if labelled {
        args.variants.clone()
    } else {
        vec![Variant {
            name: "engine".into(),
            bin_dir: bin_dir.display().to_string(),
            stages_one_in: None,
        }]
    };
    // One variant keeps its engine for all the runs of a profile, as
    // before; several get an engine each per run.
    let shared = variants.len() == 1;
    let mut profiles = Vec::new();
    for profile in &workload.profiles {
        let engine_cpus = match profile.engine_cores {
            Cores::One => &cpus.engine_one,
            Cores::All => &cpus.all,
        };
        let mut entries: Vec<ProfileReport> = variants
            .iter()
            .map(|variant| ProfileReport {
                name: profile.name.clone(),
                variant: labelled.then(|| variant.clone()),
                concurrency: profile.concurrency,
                engine_cores: Some(profile.engine_cores),
                engine_cpus: Some(engine_cpus.clone()),
                others_cpus: Some(cpus.others.clone()),
                runs: Vec::new(),
                spread_pct: None,
                across_runs: None,
            })
            .collect();
        let engine_of = |variant: &Variant| format!("engine-{}-{}", profile.name, variant.name);
        let start = |running: &mut Running, variant: &Variant| {
            crate::say(&format!(
                "starting engine {} on cpus {engine_cpus}",
                variant.name
            ));
            running.start_engine(
                &engine_of(variant),
                &stack.engine,
                &metadata_path,
                Path::new(&variant.bin_dir),
                engine_cpus,
            )
        };
        if shared {
            start(&mut running, &variants[0])?;
        }
        for n in 1..=args.repeat {
            for k in 0..variants.len() {
                let index = (k + n - 1) % variants.len();
                let variant = &variants[index];
                if !shared {
                    start(&mut running, variant)?;
                }
                crate::say(&format!(
                    "profile {}, run {n} of {}, {}: concurrency {}",
                    profile.name, args.repeat, variant.name, profile.concurrency
                ));
                let out = logs.join(format!("{}-{}-run{n}.json", profile.name, variant.name));
                // A run with errors exits 1 but still writes its report.
                let _ = std::fs::remove_file(&out);
                let mut client = pinned(&cpus.others, &harness);
                client
                    .arg("run")
                    .arg("--workload")
                    .arg(&workload_file)
                    .arg("--run-index")
                    .arg((n - 1).to_string())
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
                if let Some(one_in) = variant.stages_one_in {
                    client
                        .arg("--stages-one-in")
                        .arg(one_in.to_string())
                        .arg("--otlp-listen")
                        .arg(OTLP_RECEIVER);
                }
                let status = client.status().context("could not start the client")?;
                if !shared {
                    running.stop(&engine_of(variant));
                }
                ensure!(
                    status.success() || out.is_file(),
                    "the client failed ({status})"
                );
                let report: Report = serde_json::from_value(read_json(&out)?)?;
                entries[index]
                    .runs
                    .extend(report.profiles.into_iter().flat_map(|p| p.runs));
            }
        }
        if shared {
            running.stop(&engine_of(&variants[0]));
        }
        for mut entry in entries {
            entry.compute_spread();
            entry.compute_across_runs();
            profiles.push(entry);
        }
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
        open_loop: None,
    })
}

/// The variants of `--variant NAME=DIR` (repeated), with stages for those
/// named by `--stages NAME`, one request in `one_in` traced. Relative
/// directories are made absolute.
pub fn parse_variants(
    specs: &[String],
    stages: &[String],
    one_in: u64,
) -> anyhow::Result<Vec<Variant>> {
    let mut variants: Vec<Variant> = Vec::new();
    for spec in specs {
        let Some((name, dir)) = spec.split_once('=') else {
            bail!("--variant {spec:?} is not NAME=DIR");
        };
        ensure!(
            !name.is_empty() && !dir.is_empty(),
            "--variant {spec:?} is not NAME=DIR"
        );
        ensure!(
            name.chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'),
            "variant name {name:?} may hold only letters, digits, - and _"
        );
        ensure!(
            variants.iter().all(|v| v.name != name),
            "two variants are called {name}"
        );
        variants.push(Variant {
            name: name.to_string(),
            bin_dir: std::path::absolute(dir)?.display().to_string(),
            stages_one_in: None,
        });
    }
    ensure!(one_in > 0, "--stages-one-in must be at least 1");
    for name in stages {
        let variant = variants
            .iter_mut()
            .find(|v| &v.name == name)
            .with_context(|| format!("--stages {name}: no --variant is called {name}"))?;
        variant.stages_one_in = Some(one_in);
    }
    Ok(variants)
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
    fn variants_are_name_equals_dir_and_stages_are_marked_by_name() {
        let specs = vec![
            "upstream=/u/release".to_string(),
            "mokeql=/m/release".into(),
        ];
        let variants = parse_variants(&specs, &["mokeql".into()], 10).unwrap();
        assert_eq!(variants.len(), 2);
        assert_eq!(
            (variants[0].name.as_str(), variants[0].bin_dir.as_str()),
            ("upstream", "/u/release")
        );
        assert_eq!(variants[0].stages_one_in, None);
        assert_eq!(variants[1].stages_one_in, Some(10));
        assert!(parse_variants(&[], &[], 10).unwrap().is_empty());
    }

    #[test]
    fn bad_variants_are_refused() {
        let ok = vec!["a=/x".to_string()];
        assert!(parse_variants(&["a".into()], &[], 1).is_err());
        assert!(parse_variants(&["=/x".into()], &[], 1).is_err());
        assert!(parse_variants(&["a b=/x".into()], &[], 1).is_err());
        assert!(parse_variants(&["a=/x".into(), "a=/y".into()], &[], 1).is_err());
        assert!(parse_variants(&ok, &["b".into()], 1).is_err());
        assert!(parse_variants(&ok, &["a".into()], 0).is_err());
    }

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
