//! Check the named profiles before comparison and reject false improvements on the head.
use super::Side;
use std::fs;
use std::path::Path;

pub(super) fn validate(home: &Path, side: Side) -> Result<(), String> {
    let error = match side {
        Side::MergeBase => "invalid baseline",
        Side::Head => "invalid head measurement",
    };
    if !check_dir(home, side).map_err(|err| format!("{error}: {err}"))? {
        return Err(format!(
            "{error}: no Callgrind profiles in {}",
            home.display()
        ));
    }
    Ok(())
}

fn check_dir(dir: &Path, side: Side) -> std::io::Result<bool> {
    let (suffix, revision) = match side {
        Side::MergeBase => (format!(".out.base@{}", super::BASELINE), "merge base"),
        Side::Head => (".out".to_owned(), "head"),
    };
    let mut found_in_children = false;
    let mut has_instructions = None;
    let mut head_log = false;
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            found_in_children |= check_dir(&entry.path(), side)?;
        } else if entry.file_name().to_string_lossy().ends_with(&suffix) {
            let profile = fs::read_to_string(entry.path())?;
            let ir = instructions(&profile).ok_or_else(|| {
                std::io::Error::other(format!(
                    "{} is missing a valid Ir count",
                    entry.path().display()
                ))
            })?;
            // Each leaf is one case, possibly split across threads or dumps.
            *has_instructions.get_or_insert(false) |= ir > 0;
        } else if entry.path().extension().is_some_and(|ext| ext == "log") {
            head_log = true;
        }
    }
    match has_instructions {
        Some(true) => Ok(true),
        Some(false) => Err(std::io::Error::other(format!(
            "{} measured 0 instructions on the {revision}",
            dir.display()
        ))),
        // A renamed case leaves only the old named baseline in this directory.
        None if !found_in_children && (side == Side::MergeBase || head_log) => {
            Err(std::io::Error::other(format!(
                "{} is missing a profile on the {revision}",
                dir.display()
            )))
        }
        None => Ok(found_in_children),
    }
}

// As in iai-callgrind 0.16.1's SummaryParser, totals take precedence over summary.
fn instructions(profile: &str) -> Option<u64> {
    let mut lines = profile.lines();
    let events = lines.find_map(|line| line.strip_prefix("events:"))?;
    let ir = events
        .split_ascii_whitespace()
        .position(|event| event == "Ir")?;
    let count = |row: &str| row.split_ascii_whitespace().nth(ir)?.parse().ok();
    let mut summary = None;
    for line in lines {
        if let Some(row) = line.strip_prefix("totals:") {
            return count(row);
        }
        if let Some(row) = line.strip_prefix("summary:") {
            summary = count(row);
        }
    }
    summary
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check_case(side: Side, name: &str, files: &[(&str, &str)]) -> Result<(), String> {
        let home = std::env::temp_dir().join(format!("iai-{name}-{}", std::process::id()));
        fs::create_dir(&home).unwrap();
        let case = home.join("iai_mcp_tools_list/mcp_tools_list").join(name);
        fs::create_dir_all(&case).unwrap();
        for (suffix, contents) in files {
            fs::write(case.join(format!("callgrind.{name}.{suffix}")), contents).unwrap();
        }
        let result = validate(&home, side);
        fs::remove_dir_all(home).unwrap();
        result
    }

    #[test]
    fn a_zero_merge_base_is_a_measurement_failure() {
        let error = check_case(
            Side::MergeBase,
            "tools_list.legacy_tools_list",
            &[(
                "out.base@merge_base",
                "events: Ir Dr Dw\nsummary: 0\ntotals: 0\n",
            )],
        )
        .unwrap_err();
        assert!(error.contains("invalid baseline"), "{error}");
        assert!(
            error.contains("legacy_tools_list measured 0 instructions on the merge base"),
            "{error}"
        );
    }

    #[test]
    fn a_log_without_a_profile_is_not_a_valid_baseline() {
        let error = check_case(
            Side::MergeBase,
            "tools_list.tools_list",
            &[("log.base@merge_base", "")],
        )
        .unwrap_err();
        assert!(
            error.contains("tools_list.tools_list is missing a profile"),
            "{error}"
        );
    }

    #[test]
    fn a_renamed_case_leaves_its_old_baseline_in_the_shared_directory() {
        let home = std::env::temp_dir().join(format!("iai-rename-{}", std::process::id()));
        fs::create_dir(&home).unwrap();
        for (case, file) in [
            ("old", "callgrind.old.out.base@merge_base"),
            ("new", "callgrind.new.out"),
        ] {
            fs::create_dir(home.join(case)).unwrap();
            fs::write(home.join(case).join(file), "events: Ir\ntotals: 42\n").unwrap();
        }
        let result = validate(&home, Side::Head);
        fs::remove_dir_all(home).unwrap();
        result.unwrap();
    }

    #[test]
    fn zero_on_head_is_not_a_hundred_percent_improvement() {
        let error = check_case(
            Side::Head,
            "tools_list.head",
            &[
                ("out.base@merge_base", "events: Ir\ntotals: 42\n"),
                ("out", "events: Ir\ntotals: 0\n"),
            ],
        )
        .unwrap_err();
        assert!(error.contains("0 instructions on the head"), "{error}");
    }

    #[test]
    fn an_idle_thread_does_not_invalidate_a_nonzero_case() {
        check_case(
            Side::MergeBase,
            "tools_list.threads",
            &[
                (
                    "t1.p1.out.base@merge_base",
                    "events: Dr Ir\nsummary: 0 0\ntotals: 0 42\n",
                ),
                ("t2.p1.out.base@merge_base", "events: Dr Ir\nsummary: 2 0\n"),
            ],
        )
        .unwrap();
    }
}
