//! Writes synthetic supergraphs for the benchmarks. `cargo xtask supergraphs`
//! runs it; see the library's documentation for what a supergraph holds.

#![allow(
    clippy::print_stdout,
    clippy::print_stderr,
    reason = "a command-line tool reports what it wrote"
)]

use std::path::PathBuf;
use std::process::ExitCode;

use clap::Parser;
use synthetic_supergraph::{DEFAULT_CONNECTOR_URL, PRESETS, Shape};

/// Write deterministic synthetic OpenDD supergraphs. With no `--models` and
/// `--roles`, writes every benchmark preset (50, 500 and 2,000 models, each
/// with 1, 10 and 20 roles).
#[derive(Parser)]
#[command(name = "synthetic-supergraph")]
struct Args {
    /// The directory to write to (created if missing).
    #[arg(long, default_value = "target/synthetic-supergraphs")]
    out: PathBuf,

    /// The URL of the custom connector the supergraph's data connector link
    /// points at.
    #[arg(long, default_value = DEFAULT_CONNECTOR_URL)]
    connector_url: String,

    /// Write one supergraph of this many models (needs `--roles`).
    #[arg(long, requires = "roles")]
    models: Option<usize>,

    /// Write one supergraph of this many roles, `admin` included (needs
    /// `--models`).
    #[arg(long, requires = "models")]
    roles: Option<usize>,
}

fn main() -> ExitCode {
    let args = Args::parse();
    let shapes = match (args.models, args.roles) {
        (Some(models), Some(roles)) => match Shape::new(models, roles) {
            Ok(shape) => vec![shape],
            Err(error) => {
                eprintln!("synthetic-supergraph: {error}");
                return ExitCode::from(2);
            }
        },
        _ => PRESETS.to_vec(),
    };
    for shape in &shapes {
        match synthetic_supergraph::write(&args.out, shape, &args.connector_url) {
            Ok(path) => {
                let bytes = std::fs::metadata(&path).map_or(0, |metadata| metadata.len());
                println!("{} ({bytes} bytes)", path.display());
            }
            Err(error) => {
                eprintln!(
                    "synthetic-supergraph: could not write {} to {}: {error}",
                    shape.file_name(),
                    args.out.display()
                );
                return ExitCode::FAILURE;
            }
        }
    }
    ExitCode::SUCCESS
}
