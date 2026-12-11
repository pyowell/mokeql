//! The TIME_WAIT cap the load test needs (#184).
//!
//! A pass of `fleet` opens tens of thousands of connections from a few
//! local addresses, each bound to port 0 ([`crate::open_loop`]). When the
//! pass ends, their ports stay in TIME_WAIT, and the next pass's binds fail
//! with `Address already in use` (os error 98): its sessions never reach the
//! engine. #135's, #166's, #167's and #183's first runs lost sessions so, and over
//! the bound (H6) the sessions that should have been refused took the free
//! slots. Capping the kernel's TIME_WAIT sockets at [`CAP`] lets it drop the
//! old ones; the runs of #167, #176, #181 and #183 set it by hand. `fleet`
//! now sets it itself before it starts anything, or refuses to start.
//!
//! The setting is the machine's (its network namespace's), and needs root:
//! the harness writes it directly when it runs as root, else through
//! `sudo -n` (a boat sandbox has password-less sudo; a developer machine
//! may not, and is then told the one command to run). It is left set when
//! the load test ends, and the log says how to put the old value back.

use serde::{Deserialize, Serialize};

/// The kernel setting, as `sysctl` names it.
pub const SYSCTL: &str = "net.ipv4.tcp_max_tw_buckets";
/// The same, as a file.
pub const PROC_FILE: &str = "/proc/sys/net/ipv4/tcp_max_tw_buckets";
/// The cap: the value every capped run so far used.
pub const CAP: u64 = 4_096;

/// What the load test found and did, kept in its report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimeWaitCap {
    /// [`SYSCTL`] before the load test.
    pub was: u64,
    /// [`SYSCTL`] the load test ran with: at most [`CAP`].
    pub now: u64,
    /// How the harness set it; `None` when it already was at most [`CAP`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub set_by: Option<String>,
}

impl TimeWaitCap {
    /// The log line: what was found, and what was done.
    pub fn describe(&self) -> String {
        match &self.set_by {
            None => format!(
                "TIME_WAIT already capped: {SYSCTL} is {}, at most {CAP}",
                self.was
            ),
            Some(how) => format!(
                "capped TIME_WAIT for the load test: {SYSCTL} {} -> {} ({how}); it stays so \
                 until reboot, and `sudo sysctl -w {SYSCTL}={}` puts it back",
                self.was, self.now, self.was
            ),
        }
    }
}

/// Caps TIME_WAIT on this machine at [`CAP`], unless it already is at most
/// that, and says what it found and did; an error, naming the command to
/// run, when it cannot.
pub fn ensure_capped() -> anyhow::Result<TimeWaitCap> {
    let cap = ensure_capped_with(&|| std::fs::read_to_string(PROC_FILE), &set_cap)?;
    crate::say(&cap.describe());
    Ok(cap)
}

/// [`ensure_capped`] with its reading of [`PROC_FILE`] (`read`) and its
/// setting of [`SYSCTL`] to [`CAP`] (`set`: how it did, or why it could
/// not) given, so that each way it can go is tested. The value is read
/// again after `set`, which must have brought it to at most [`CAP`].
pub fn ensure_capped_with(
    read: &dyn Fn() -> std::io::Result<String>,
    set: &dyn Fn() -> Result<String, String>,
) -> anyhow::Result<TimeWaitCap> {
    let value = || -> anyhow::Result<u64> {
        let text = read().map_err(|error| {
            anyhow::anyhow!(
                "could not read {PROC_FILE} ({error}): the load test runs on Linux, where it caps \
                 TIME_WAIT ({SYSCTL}) at {CAP} first (#184)"
            )
        })?;
        text.trim()
            .parse()
            .map_err(|error| anyhow::anyhow!("{PROC_FILE} reads {:?}: {error}", text.trim()))
    };
    let was = value()?;
    if was <= CAP {
        return Ok(TimeWaitCap {
            was,
            now: was,
            set_by: None,
        });
    }
    let refuse = |why: &str| {
        anyhow::anyhow!(
            "{SYSCTL} is {was}, above the {CAP} the load test needs, and the harness could not \
             lower it ({why}). Without the cap, the ports one pass leaves in TIME_WAIT make the \
             next pass's connections fail to bind (`Address already in use`) and lose sessions \
             (#184). Run `sudo sysctl -w {SYSCTL}={CAP}` and start the load test again."
        )
    };
    let how = set().map_err(|why| refuse(why.as_str()))?;
    let now = value()?;
    if now > CAP {
        return Err(refuse(
            format!("after {how}, it still reads {now}").as_str(),
        ));
    }
    Ok(TimeWaitCap {
        was,
        now,
        set_by: Some(how),
    })
}

/// Sets [`SYSCTL`] to [`CAP`]: by writing [`PROC_FILE`] (as root), else
/// with `sudo -n sysctl -w` (password-less sudo). How it did, or both
/// reasons it could not.
fn set_cap() -> Result<String, String> {
    let direct = match std::fs::write(PROC_FILE, CAP.to_string()) {
        Ok(()) => return Ok(format!("wrote {CAP} to {PROC_FILE}")),
        Err(error) => format!("writing {PROC_FILE}: {error}"),
    };
    let assignment = format!("{SYSCTL}={CAP}");
    let sudo = std::process::Command::new("sudo")
        .args(["-n", "sysctl", "-w", assignment.as_str()])
        .output();
    match sudo {
        Ok(out) if out.status.success() => Ok(format!("sudo -n sysctl -w {assignment}")),
        Ok(out) => Err(format!(
            "{direct}; sudo -n sysctl -w {assignment}: {} ({})",
            String::from_utf8_lossy(&out.stderr).trim(),
            out.status
        )),
        Err(error) => Err(format!("{direct}; could not run sudo: {error}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    /// A `read` that gives `values` in turn, the last one again after them.
    fn reads(values: &[&'static str]) -> impl Fn() -> std::io::Result<String> {
        let values = values.to_vec();
        let next = Cell::new(0);
        move || {
            let k = next.get();
            next.set(k + 1);
            Ok(values[k.min(values.len() - 1)].to_string())
        }
    }

    fn never_set() -> Result<String, String> {
        panic!("the cap was already there: nothing is set")
    }

    #[test]
    fn a_cap_already_at_or_under_4096_is_left_as_it_is() {
        for value in ["4096\n", "1024\n"] {
            let cap = ensure_capped_with(&reads(&[value]), &never_set).unwrap();
            let n = value.trim().parse().unwrap();
            assert_eq!(
                cap,
                TimeWaitCap {
                    was: n,
                    now: n,
                    set_by: None
                }
            );
            assert!(
                cap.describe().contains("already capped"),
                "{}",
                cap.describe()
            );
        }
    }

    /// The kernel's default (a boat large sandbox's: 65,536, or more on a
    /// larger machine) is lowered, and the log says from what and how to put
    /// it back.
    #[test]
    fn a_higher_value_is_capped_and_the_log_says_how_to_undo_it() {
        let set = Cell::new(0);
        let cap = ensure_capped_with(
            &reads(&["65536\n", "4096\n"]),
            &|| -> Result<String, String> {
                set.set(set.get() + 1);
                Ok(format!("sudo -n sysctl -w {SYSCTL}={CAP}"))
            },
        )
        .unwrap();
        assert_eq!(set.get(), 1);
        assert_eq!((cap.was, cap.now), (65_536, CAP));
        assert_eq!(
            cap.set_by.as_deref(),
            Some("sudo -n sysctl -w net.ipv4.tcp_max_tw_buckets=4096")
        );
        let line = cap.describe();
        assert!(line.contains("65536 -> 4096"), "{line}");
        assert!(
            line.contains("sudo sysctl -w net.ipv4.tcp_max_tw_buckets=65536"),
            "{line}"
        );
    }

    /// Without the privileges to set it (a developer machine with no
    /// password-less sudo), the load test refuses to start, and names the
    /// one command that lets it.
    #[test]
    fn without_the_privileges_to_set_it_the_load_test_refuses_with_the_command_to_run() {
        let error = ensure_capped_with(&reads(&["262144"]), &|| -> Result<String, String> {
            Err("sudo: a password is required".into())
        })
        .unwrap_err()
        .to_string();
        assert!(error.contains("is 262144, above the 4096"), "{error}");
        assert!(error.contains("sudo: a password is required"), "{error}");
        assert!(
            error.contains("Run `sudo sysctl -w net.ipv4.tcp_max_tw_buckets=4096`"),
            "{error}"
        );
    }

    /// A setting that did not take (the value reads the same after it) is a
    /// refusal too, never a load test run without the cap.
    #[test]
    fn a_setting_that_did_not_take_is_refused() {
        let error = ensure_capped_with(&reads(&["65536"]), &|| -> Result<String, String> {
            Ok("wrote it".into())
        })
        .unwrap_err()
        .to_string();
        assert!(
            error.contains("after wrote it, it still reads 65536"),
            "{error}"
        );
    }

    /// Off Linux there is no such file: the load test says it runs on
    /// Linux, and does not start.
    #[test]
    fn with_no_proc_file_the_load_test_says_it_runs_on_linux() {
        let error = ensure_capped_with(
            &|| -> std::io::Result<String> {
                Err(std::io::Error::from(std::io::ErrorKind::NotFound))
            },
            &never_set,
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("runs on Linux"), "{error}");
        assert!(error.contains(PROC_FILE), "{error}");
    }
}
