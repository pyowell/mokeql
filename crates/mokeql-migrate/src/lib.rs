//! `mokeql migrate`: converts metadata written for the upstream engine to
//! MokeQL's names, once (ADR 0011, #46).
//!
//! MokeQL accepts only `x-mokeql-*` names and has no aliases (ADR 0003), so
//! metadata written for upstream stops matching: its permissions read
//! session variables with the old prefix, and its auth config names the old
//! claims and namespace. This crate rewrites those names in a copy of each
//! file, taking the new names from `mokeql-brand`, and reports every change
//! and every old name it left as is. [`convert`] converts one JSON document;
//! [`run`] does a file or a directory as the command line asks.

mod convert;
mod old_names;

use std::collections::HashSet;
use std::fmt;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

pub use convert::{Change, Conversion, LeftAsIs, Why, convert};

/// The arguments of `mokeql migrate`.
#[derive(Debug, Clone, clap::Parser)]
#[command(name = "migrate", about = ABOUT, long_about = long_about())]
pub struct Args {
    /// An OpenDD metadata or auth config JSON file, or a directory: every
    /// .json file under it (names starting with a dot are skipped).
    #[arg(value_name = "PATH")]
    pub input: PathBuf,

    /// Where to write the converted copy: a file for a file, a directory for
    /// a directory (created if missing; it may not be inside the input, and
    /// no copy may land on an input file). Files with nothing to change are
    /// copied as they are.
    #[arg(short, long, value_name = "PATH", conflicts_with = "in_place")]
    pub output: Option<PathBuf>,

    /// Rewrite the input files that change, instead of writing a copy.
    #[arg(long)]
    pub in_place: bool,
}

/// What a run writes, as `--output` and `--in-place` choose.
#[derive(Clone, Copy)]
enum Mode<'a> {
    /// Neither: only the report.
    Report,
    /// `--output`: a copy there.
    Copy(&'a Path),
    /// `--in-place`: over the input files that change.
    InPlace,
}

impl Args {
    fn mode(&self) -> Mode<'_> {
        match (&self.output, self.in_place) {
            (_, true) => Mode::InPlace,
            (Some(output), false) => Mode::Copy(output),
            (None, false) => Mode::Report,
        }
    }
}

/// The one-line help, in the list of `mokeql`'s commands.
const ABOUT: &str =
    "Convert metadata written for the upstream engine to MokeQL's x-mokeql-* names, once";

/// `mokeql migrate --help`. It describes the old names rather than spelling
/// them, so no help text names the upstream brand (spec 08, "CI guard"); the
/// report quotes them from the user's own files.
fn long_about() -> String {
    let new_prefix = mokeql_brand::NAME_PREFIX;
    let new_namespace = mokeql_brand::JWT_DEFAULT_NAMESPACE;
    let new_plugin_header = mokeql_brand::PLUGIN_AUTH_HEADER;
    format!(
        "Convert metadata written for the upstream engine to MokeQL's names, once.

MokeQL accepts only its own names, with no aliases, so metadata written for
the upstream engine is converted once with this command. It reads an OpenDD
metadata or auth config JSON file, or every .json file under a directory, and
rewrites the upstream engine's names to MokeQL's:

  - session variables with the upstream prefix to {new_prefix}*, wherever
    metadata names one: permissions, presets, authorization rules,
    relationship mappings, connector argument presets, trace attribute
    mappings, noAuth session variables and JWT claim mappings (including the
    default and allowed role claims);
  - forwarded header names with the upstream prefix (such as the role and
    auth mode headers) to {new_prefix}*;
  - the upstream default JWT claims namespace to {new_namespace};
  - JSON Schema $schema, $id and $ref URLs of the upstream metadata schema to
    MokeQL's;
  - the upstream plugin examples' header to {new_plugin_header} (the plugin
    must accept the new name).

It prints every change (file, JSON pointer in the input, old and new), then
every key or string that still holds an upstream name but is left as is, such
as a literal value, a JWT claim path (tokens decide those) or a header another
service reads: check those by hand. Converting converted metadata changes
nothing.

Without --output or --in-place it only prints the report. Exit status: 0 when
nothing is left as is, 1 when something is (the files are still written), 2 on
an error (an input that cannot be read or is not JSON stops the run before
anything is written)."
    )
}

/// Runs `mokeql migrate`: prints the report on standard output and any error
/// on standard error, and returns the exit status: 0 when nothing is left as
/// is, 1 when something is, 2 on an error.
pub fn main(args: &Args) -> i32 {
    let mut stdout = io::stdout().lock();
    match run(args, &mut stdout) {
        Ok(summary) if summary.left_as_is == 0 => 0,
        Ok(_) => 1,
        Err(error) => {
            let _ = writeln!(io::stderr(), "mokeql migrate: {error}");
            2
        }
    }
}

/// What a run did, in numbers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Summary {
    pub files: usize,
    pub changes: usize,
    pub left_as_is: usize,
    /// Files written: copies, or input files rewritten in place.
    pub written: usize,
}

/// Why a run stopped. Nothing is written when one is found while reading.
#[derive(Debug)]
pub struct Error(String);

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

fn io_error(path: &Path, what: &str, error: &io::Error) -> Error {
    Error(format!("{}: could not {what}: {error}", path.display()))
}

/// An input file and where its converted copy goes (`None`: nowhere).
struct Target {
    input: PathBuf,
    output: Option<PathBuf>,
}

/// An input file, read and converted.
struct InputFile {
    target: Target,
    text: String,
    conversion: Conversion,
}

impl InputFile {
    /// Writes the converted copy, if it has somewhere to go: the converted
    /// document if anything changed, else the input as it was. An unchanged
    /// file rewritten in place is left alone. Returns whether it wrote.
    fn write(&self) -> Result<bool, Error> {
        let Some(output) = &self.target.output else {
            return Ok(false);
        };
        let unchanged = self.conversion.changes.is_empty();
        if unchanged && *output == self.target.input {
            return Ok(false);
        }
        let text = if unchanged {
            self.text.clone()
        } else {
            let mut text =
                serde_json::to_string_pretty(&self.conversion.document).map_err(|error| {
                    Error(format!(
                        "{}: could not serialize: {error}",
                        output.display()
                    ))
                })?;
            text.push('\n');
            text
        };
        if let Some(parent) = output
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
        {
            fs::create_dir_all(parent).map_err(|error| io_error(parent, "create", &error))?;
        }
        fs::write(output, text).map_err(|error| io_error(output, "write", &error))?;
        Ok(true)
    }
}

/// Converts what `args` names and writes the report to `report`. Every
/// input is read and converted before anything is written.
pub fn run(args: &Args, report: &mut dyn Write) -> Result<Summary, Error> {
    let mode = args.mode();
    let mut files = Vec::new();
    for target in plan(&args.input, mode)? {
        let input = &target.input;
        let text = fs::read_to_string(input).map_err(|error| io_error(input, "read", &error))?;
        let document = serde_json::from_str(&text)
            .map_err(|error| Error(format!("{}: not JSON: {error}", input.display())))?;
        files.push(InputFile {
            target,
            text,
            conversion: convert(document),
        });
    }

    let mut written = 0;
    for file in &files {
        if file.write()? {
            written += 1;
        }
    }

    let summary = Summary {
        files: files.len(),
        changes: files.iter().map(|file| file.conversion.changes.len()).sum(),
        left_as_is: files
            .iter()
            .map(|file| file.conversion.left_as_is.len())
            .sum(),
        written,
    };
    write_report(mode, &files, summary, report)
        .map_err(|error| Error(format!("could not write the report: {error}")))?;
    Ok(summary)
}

/// Each input file under `input` and where its copy goes. A copy may land
/// neither inside an input directory nor on an input file.
fn plan(input: &Path, mode: Mode<'_>) -> Result<Vec<Target>, Error> {
    let metadata = fs::metadata(input).map_err(|error| io_error(input, "read", &error))?;
    let is_dir = metadata.is_dir();

    let relative_paths = if is_dir {
        let mut found = Vec::new();
        json_files(input, Path::new(""), &mut found)?;
        found
    } else {
        vec![PathBuf::new()]
    };
    let targets: Vec<Target> = relative_paths
        .into_iter()
        .map(|relative| {
            let output = match mode {
                Mode::Report => None,
                Mode::InPlace => Some(under(input, &relative)),
                Mode::Copy(output) => Some(under(output, &relative)),
            };
            Target {
                input: under(input, &relative),
                output,
            }
        })
        .collect();

    if let Mode::Copy(output) = mode {
        if is_dir && resolve(output).starts_with(resolve(input)) {
            return Err(Error(format!(
                "{}: --output is inside the input directory; pass --in-place to rewrite \
                 the input, or write the copy elsewhere",
                output.display()
            )));
        }
        let inputs: HashSet<PathBuf> = targets
            .iter()
            .map(|target| resolve(&target.input))
            .collect();
        if let Some(target) = targets.iter().find(|target| {
            target
                .output
                .as_ref()
                .is_some_and(|output| inputs.contains(&resolve(output)))
        }) {
            return Err(Error(format!(
                "{}: --output would overwrite this input file; pass --in-place to rewrite \
                 the input, or write the copy elsewhere",
                target.output.as_ref().unwrap_or(&target.input).display()
            )));
        }
    }
    Ok(targets)
}

/// `relative` under `base`; `base` itself for an empty `relative` (a file
/// input), which `Path::join` would end with a separator.
fn under(base: &Path, relative: &Path) -> PathBuf {
    if relative.as_os_str().is_empty() {
        base.to_path_buf()
    } else {
        base.join(relative)
    }
}

/// Adds the `.json` files under `root/relative` to `found`, relative to
/// `root`, in name order. Skips names starting with a dot, and does not
/// follow links to directories.
fn json_files(root: &Path, relative: &Path, found: &mut Vec<PathBuf>) -> Result<(), Error> {
    let dir = root.join(relative);
    let mut entries = fs::read_dir(&dir)
        .and_then(Iterator::collect::<Result<Vec<_>, _>>)
        .map_err(|error| io_error(&dir, "list", &error))?;
    entries.sort_by_key(fs::DirEntry::file_name);
    for entry in entries {
        let name = entry.file_name();
        if name.to_string_lossy().starts_with('.') {
            continue;
        }
        let path = relative.join(&name);
        let file_type = entry
            .file_type()
            .map_err(|error| io_error(&entry.path(), "read", &error))?;
        if file_type.is_dir() {
            json_files(root, &path, found)?;
        } else if path
            .extension()
            .is_some_and(|extension| extension == "json")
            && entry.path().is_file()
        {
            found.push(path);
        }
    }
    Ok(())
}

/// `path` made absolute with links resolved, as far as it exists, so two
/// spellings of one path compare equal even before it is created.
fn resolve(path: &Path) -> PathBuf {
    let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let mut missing = Vec::new();
    let mut existing = absolute.as_path();
    loop {
        if let Ok(mut resolved) = existing.canonicalize() {
            resolved.extend(missing.iter().rev());
            return resolved;
        }
        match (existing.parent(), existing.file_name()) {
            (Some(parent), Some(name)) => {
                missing.push(name);
                existing = parent;
            }
            _ => return absolute,
        }
    }
}

/// The report: one line per change, then one per name left as is, file by
/// file, then a summary.
fn write_report(
    mode: Mode<'_>,
    files: &[InputFile],
    summary: Summary,
    report: &mut dyn Write,
) -> io::Result<()> {
    for file in files {
        let name = file.target.input.display();
        for change in &file.conversion.changes {
            writeln!(
                report,
                "{name}: {}: {} -> {}",
                change.path,
                quoted(&change.old),
                quoted(&change.new)
            )?;
        }
        for left in &file.conversion.left_as_is {
            match &left.why {
                Why::NotRewritten => {
                    writeln!(
                        report,
                        "{name}: {}: left as is: {}",
                        left.path,
                        quoted(&left.text)
                    )?;
                }
                Why::NewNameTaken { new } => writeln!(
                    report,
                    "{name}: {}: left as is, {} is already there: {}",
                    left.path,
                    quoted(new),
                    quoted(&left.text)
                )?,
            }
        }
    }

    let what = format!(
        "{}: {}, {} left as is",
        plural(summary.files, "file"),
        plural(summary.changes, "change"),
        plural(summary.left_as_is, "name"),
    );
    let written = plural(summary.written, "file");
    let outcome = match mode {
        Mode::InPlace => format!("rewrote {written} in place"),
        Mode::Copy(output) => format!("wrote {written} to {}", output.display()),
        Mode::Report => "nothing written (pass --output or --in-place to write)".to_owned(),
    };
    writeln!(report, "{what}; {outcome}.")
}

/// `text` as a JSON string, so quotes and control characters stay readable.
fn quoted(text: &str) -> String {
    serde_json::Value::from(text).to_string()
}

/// "1 file", "2 files".
fn plural(n: usize, noun: &str) -> String {
    if n == 1 {
        format!("1 {noun}")
    } else {
        format!("{n} {noun}s")
    }
}
