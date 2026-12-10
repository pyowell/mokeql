//! What the open loop reads from `/proc` (Linux): the engine's resident
//! memory, the kernel's TCP socket counts, file-descriptor limits and the
//! ephemeral port range; and spec 02 H3's memory per session.
//!
//! H3: (RSS with every session connected and idle − RSS at zero
//! connections, both after the same warm-up) ÷ sessions, at most 16 KiB on
//! HTTP/1.1 and 40 KiB on HTTP/2 (Paul, Dec 9, 2026, #167). Kernel socket
//! memory (`/proc/net/sockstat`) is reported beside it and not counted. The
//! figure read again after the steps, idle again, exceeds the first by at
//! most 10 % of the budget unless memory leaks.

#![allow(
    clippy::cast_precision_loss,
    reason = "byte counts far below 2^52, reported as floats"
)]

use std::path::Path;

use anyhow::Context;
use serde::{Deserialize, Serialize};

use crate::workload::Http;

/// spec 02 H3's budget per idle connected session, in bytes.
pub fn budget_bytes(http: Http) -> u64 {
    match http {
        Http::Http1 => 16 * 1024,
        Http::Http2 => 40 * 1024,
    }
}

/// Growth of memory per session above which H3 calls it a leak, in percent
/// of the budget ([`leak_bound_bytes`]).
pub const LEAK_PCT: f64 = 10.0;

/// spec 02 H3's leak bound: the most memory per session may grow after the
/// steps, in bytes, [`LEAK_PCT`] of the budget. Judged against the budget,
/// not the figure, so it does not tighten as the figure falls (#167).
pub fn leak_bound_bytes(http: Http) -> f64 {
    budget_bytes(http) as f64 * LEAK_PCT / 100.0
}

/// spec 02 H3: how long every session must have been idle before the
/// reading, in seconds, at least.
pub const MIN_IDLE_SECONDS: u64 = 5;

/// The bytes the kernel's `/proc/net/sockstat` `mem` counts in: its pages.
/// 4 KiB on the x86-64 and arm64 Linux the harness runs on.
pub const SOCKSTAT_PAGE_BYTES: u64 = 4096;

/// One reading: the engine's RSS and, beside it, the kernel's TCP sockets.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Reading {
    /// Seconds since the run started.
    pub at_s: f64,
    /// `Rss` of `/proc/<pid>/smaps_rollup`.
    pub rss_bytes: u64,
    /// `/proc/net/sockstat`'s TCP line, for the whole network namespace:
    /// on one machine, the harness's own sockets are in it too.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tcp: Option<Sockstat>,
}

/// `/proc/net/sockstat`'s `TCP:` line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sockstat {
    pub inuse: u64,
    pub orphan: u64,
    pub tw: u64,
    pub alloc: u64,
    /// `mem` in bytes: its pages times [`SOCKSTAT_PAGE_BYTES`].
    pub mem_bytes: u64,
}

/// spec 02 H3, from three readings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MemoryReport {
    pub pid: u32,
    pub http: Http,
    /// The sessions connected when idle memory was read: the divisor.
    pub sessions: u64,
    /// How long they had been idle; under [`MIN_IDLE_SECONDS`] the figure is
    /// not H3's, and `within_budget` is `None`.
    pub idle_seconds: u64,
    /// After the warm-up, with no connection open.
    pub zero_connections: Reading,
    /// Every session connected, has sent one request, and has stayed idle.
    pub idle_sessions: Reading,
    /// The H3 figure: `(idle − zero) ÷ sessions`; `None` when RSS fell.
    pub per_session_bytes: Option<f64>,
    pub budget_bytes: u64,
    pub within_budget: Option<bool>,
    /// The same, after the steps, every session idle again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idle_after_steps: Option<Reading>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub per_session_after_bytes: Option<f64>,
    /// How far the figure grew, in percent of the first figure (reported).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub growth_pct: Option<f64>,
    /// How far the figure grew, in bytes per session; over
    /// [`leak_bound_bytes`] is a leak.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub growth_bytes: Option<f64>,
}

impl MemoryReport {
    pub fn new(
        pid: u32,
        http: Http,
        sessions: u64,
        idle_seconds: u64,
        zero_connections: Reading,
        idle_sessions: Reading,
    ) -> Self {
        let per_session_bytes = per_session(
            zero_connections.rss_bytes,
            idle_sessions.rss_bytes,
            sessions,
        );
        let budget = budget_bytes(http);
        Self {
            pid,
            http,
            sessions,
            idle_seconds,
            zero_connections,
            idle_sessions,
            per_session_bytes,
            budget_bytes: budget,
            within_budget: per_session_bytes
                .filter(|_| idle_seconds >= MIN_IDLE_SECONDS)
                .map(|b| b <= budget as f64),
            idle_after_steps: None,
            per_session_after_bytes: None,
            growth_pct: None,
            growth_bytes: None,
        }
    }

    /// Adds the reading after the steps and the growth since the first.
    pub fn after_steps(&mut self, reading: Reading) {
        let after = per_session(
            self.zero_connections.rss_bytes,
            reading.rss_bytes,
            self.sessions,
        );
        self.per_session_after_bytes = after;
        self.growth_pct = match (self.per_session_bytes, after) {
            (Some(before), Some(after)) if before > 0.0 => {
                Some(round1((after - before) / before * 100.0))
            }
            _ => None,
        };
        self.growth_bytes = match (self.per_session_bytes, after) {
            (Some(before), Some(after)) => Some(round1(after - before)),
            _ => None,
        };
        self.idle_after_steps = Some(reading);
    }
}

/// H3's memory per session, in bytes, to 0.1: `None` with no sessions or
/// when RSS fell.
pub fn per_session(zero_rss: u64, idle_rss: u64, sessions: u64) -> Option<f64> {
    if sessions == 0 || idle_rss < zero_rss {
        return None;
    }
    Some(round1((idle_rss - zero_rss) as f64 / sessions as f64))
}

fn round1(x: f64) -> f64 {
    (x * 10.0).round() / 10.0
}

/// Reads process `pid`'s RSS and the TCP socket counts, `at_s` seconds in.
pub fn read(pid: u32, at_s: f64) -> anyhow::Result<Reading> {
    let path = format!("/proc/{pid}/smaps_rollup");
    let text = std::fs::read_to_string(&path).with_context(|| format!("could not read {path}"))?;
    let rss_bytes = rss_bytes(&text).with_context(|| format!("{path} has no Rss line"))?;
    let tcp = std::fs::read_to_string("/proc/net/sockstat")
        .ok()
        .and_then(|t| sockstat(&t));
    Ok(Reading {
        at_s: (at_s * 1000.0).round() / 1000.0,
        rss_bytes,
        tcp,
    })
}

/// The `Rss:` line of `smaps_rollup`, in bytes (the file gives kB).
pub fn rss_bytes(smaps_rollup: &str) -> Option<u64> {
    smaps_rollup.lines().find_map(|line| {
        let rest = line.strip_prefix("Rss:")?;
        let mut words = rest.split_whitespace();
        let value: u64 = words.next()?.parse().ok()?;
        match words.next() {
            Some("kB") => Some(value * 1024),
            _ => None,
        }
    })
}

/// The `TCP:` line of `/proc/net/sockstat`.
pub fn sockstat(text: &str) -> Option<Sockstat> {
    let line = text.lines().find_map(|l| l.strip_prefix("TCP:"))?;
    let words: Vec<&str> = line.split_whitespace().collect();
    let field = |name: &str| -> Option<u64> {
        let at = words.iter().position(|w| *w == name)?;
        words.get(at + 1)?.parse().ok()
    };
    Some(Sockstat {
        inuse: field("inuse")?,
        orphan: field("orphan")?,
        tw: field("tw")?,
        alloc: field("alloc")?,
        mem_bytes: field("mem")? * SOCKSTAT_PAGE_BYTES,
    })
}

/// The soft limit on open files in a `/proc/<pid>/limits` text; `None` when
/// absent or unlimited.
pub fn open_files_limit(limits: &str) -> Option<u64> {
    let line = limits.lines().find(|l| l.starts_with("Max open files"))?;
    line["Max open files".len()..]
        .split_whitespace()
        .next()?
        .parse()
        .ok()
}

/// The soft open-files limit of process `pid` (`self` for this one), when
/// `/proc` tells it.
pub fn open_files_limit_of(pid: &str) -> Option<u64> {
    std::fs::read_to_string(Path::new("/proc").join(pid).join("limits"))
        .ok()
        .and_then(|t| open_files_limit(&t))
}

/// Descriptors a process needs for `sessions` connections, with room for
/// everything else it holds open.
pub fn files_needed(sessions: u64) -> u64 {
    sessions + 256
}

/// An error unless `limit` (when known) allows `sessions` connections.
pub fn check_files(who: &str, limit: Option<u64>, sessions: u64) -> anyhow::Result<()> {
    let needed = files_needed(sessions);
    if let Some(limit) = limit {
        anyhow::ensure!(
            limit >= needed,
            "{who} may open {limit} files, but {sessions} sessions need {needed}: \
             raise the limit (`ulimit -n {needed}` in the shell that starts it)"
        );
    }
    Ok(())
}

/// How many ephemeral ports one source address has towards one
/// destination: the size of `ip_local_port_range` (`lo hi`, inclusive).
pub fn ports_per_address(port_range: &str) -> Option<u64> {
    let mut words = port_range.split_whitespace();
    let lo: u64 = words.next()?.parse().ok()?;
    let hi: u64 = words.next()?.parse().ok()?;
    (hi >= lo).then(|| hi - lo + 1)
}

/// This machine's ephemeral ports per source address: from
/// `/proc/sys/net/ipv4/ip_local_port_range`, else Linux's default
/// (32768 to 60999).
pub fn local_ports() -> u64 {
    std::fs::read_to_string("/proc/sys/net/ipv4/ip_local_port_range")
        .ok()
        .and_then(|t| ports_per_address(&t))
        .unwrap_or(60999 - 32768 + 1)
}

/// Source addresses `sessions` connections to one destination need, with
/// a tenth of each address's ports left for everything else.
pub fn addresses_needed(sessions: u64, ports: u64) -> u64 {
    let usable = (ports - ports / 10).max(1);
    sessions.div_ceil(usable).max(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SMAPS: &str = "\
55d4a0a00000-7ffd3a1fe000 ---p 00000000 00:00 0                          [rollup]
Rss:              204800 kB
Pss:              200000 kB
Pss_Anon:         190000 kB
";

    #[test]
    fn rss_is_read_from_smaps_rollup_in_bytes() {
        assert_eq!(rss_bytes(SMAPS), Some(204_800 * 1024));
        assert_eq!(rss_bytes("Pss: 1 kB\n"), None);
    }

    #[test]
    fn sockstat_s_tcp_line_is_read() {
        let text = "sockets: used 1200\nTCP: inuse 1003 orphan 0 tw 5 alloc 1010 mem 300\nUDP: inuse 2 mem 1\n";
        assert_eq!(
            sockstat(text),
            Some(Sockstat {
                inuse: 1003,
                orphan: 0,
                tw: 5,
                alloc: 1010,
                mem_bytes: 300 * 4096
            })
        );
        assert_eq!(sockstat("UDP: inuse 2 mem 1\n"), None);
    }

    /// H3 on fixed readings: 1,000 sessions that add 15,625,000 bytes cost
    /// 15,625 bytes each, inside HTTP/1.1's 16 KiB; the same on HTTP/2 is
    /// inside 40 KiB; 20,000 bytes each is over 16 KiB.
    #[test]
    fn memory_per_session_is_the_idle_rise_over_the_sessions() {
        let reading = |rss_bytes| Reading {
            at_s: 0.0,
            rss_bytes,
            tcp: None,
        };
        let zero = 100_000_000;
        let report = MemoryReport::new(
            1,
            Http::Http1,
            1_000,
            5,
            reading(zero),
            reading(zero + 15_625_000),
        );
        assert_eq!(report.per_session_bytes, Some(15_625.0));
        assert_eq!(report.budget_bytes, 16_384);
        assert_eq!(report.within_budget, Some(true));
        let over = MemoryReport::new(
            1,
            Http::Http1,
            1_000,
            5,
            reading(zero),
            reading(zero + 20_000_000),
        );
        assert_eq!(over.within_budget, Some(false));
        let h2 = MemoryReport::new(
            1,
            Http::Http2,
            1_000,
            5,
            reading(zero),
            reading(zero + 20_000_000),
        );
        assert_eq!((h2.budget_bytes, h2.within_budget), (40_960, Some(true)));
        // Idle under 5 s: a figure, but not judged against the budget.
        let short = MemoryReport::new(
            1,
            Http::Http1,
            1_000,
            4,
            reading(zero),
            reading(zero + 1_000),
        );
        assert_eq!(
            (short.per_session_bytes, short.within_budget),
            (Some(1.0), None)
        );
        // A third of a byte is kept to 0.1.
        assert_eq!(per_session(0, 1_000, 3), Some(333.3));
        assert_eq!(per_session(10, 5, 3), None);
        assert_eq!(per_session(0, 5, 0), None);
    }

    #[test]
    fn growth_after_the_steps_is_against_the_first_figure() {
        let reading = |rss_bytes| Reading {
            at_s: 0.0,
            rss_bytes,
            tcp: None,
        };
        let mut report =
            MemoryReport::new(1, Http::Http1, 1_000, 5, reading(0), reading(10_000_000));
        report.after_steps(reading(11_200_000));
        assert_eq!(report.per_session_after_bytes, Some(11_200.0));
        assert_eq!(report.growth_pct, Some(12.0));
        assert_eq!(report.growth_bytes, Some(1_200.0));
    }

    /// H3's leak bound is 10 % of the budget, whatever the figure: 1,638.4 B
    /// on HTTP/1.1 and 4,096 B on HTTP/2. 12 % of a 10,000 B figure
    /// (1,200 B) is within it on HTTP/1.1; 2,000 B is not.
    #[test]
    fn growth_is_judged_against_the_budget() {
        assert!((leak_bound_bytes(Http::Http1) - 1_638.4).abs() < 1e-9);
        assert!((leak_bound_bytes(Http::Http2) - 4_096.0).abs() < 1e-9);
        let reading = |rss_bytes| Reading {
            at_s: 0.0,
            rss_bytes,
            tcp: None,
        };
        let mut report =
            MemoryReport::new(1, Http::Http1, 1_000, 5, reading(0), reading(10_000_000));
        report.after_steps(reading(11_200_000));
        assert!(report.growth_bytes.unwrap() <= leak_bound_bytes(Http::Http1));
        report.after_steps(reading(12_000_000));
        assert_eq!(report.growth_bytes, Some(2_000.0));
        assert!(report.growth_bytes.unwrap() > leak_bound_bytes(Http::Http1));
    }

    #[test]
    fn the_open_files_limit_is_read_and_checked() {
        let limits = "\
Limit                     Soft Limit           Hard Limit           Units
Max processes             63432                63432                processes
Max open files            1024                 524288               files
";
        assert_eq!(open_files_limit(limits), Some(1024));
        let unlimited =
            "Max open files            unlimited            unlimited            files\n";
        assert_eq!(open_files_limit(unlimited), None);
        assert!(check_files("the harness", Some(1024), 768).is_ok());
        let error = check_files("the harness", Some(1024), 1_000)
            .unwrap_err()
            .to_string();
        assert!(error.contains("ulimit -n 1256"), "{error}");
        assert!(check_files("the harness", None, 1_000_000).is_ok());
    }

    #[test]
    fn source_addresses_are_counted_from_the_port_range() {
        assert_eq!(ports_per_address("32768\t60999\n"), Some(28_232));
        assert_eq!(ports_per_address("5 4"), None);
        assert_eq!(addresses_needed(1_000, 28_232), 1);
        // 25,409 usable ports per address.
        assert_eq!(addresses_needed(25_409, 28_232), 1);
        assert_eq!(addresses_needed(25_410, 28_232), 2);
        assert_eq!(addresses_needed(500_000, 28_232), 20);
    }
}
