//! The verified-token cache's counters (ADR 0020, section 3; #166) in the
//! Prometheus text format, for the engine's `/metrics`: MokeQL's own code.
//!
//! The totals of every cache of the node ([`stats`]): counters from the
//! node's start, never going back (a cache dropped when a config is loaded
//! again keeps its counts in the totals), and gauges of what the caches hold
//! now. The names are provisional until the engine's other metrics (the
//! admission counters of ADR 0020, section 7, #164) settle a scheme; the
//! latency harness reads them (`crates/latency-harness/src/cache_stats.rs`).

pub use crate::verified_token_cache::{Stats, stats};

/// Tokens served from the cache.
pub const HITS: &str = "mokeql_jwt_verified_token_cache_hits_total";
/// Tokens looked up and not served (then verified in full).
pub const MISSES: &str = "mokeql_jwt_verified_token_cache_misses_total";
/// Verified tokens stored.
pub const INSERTS: &str = "mokeql_jwt_verified_token_cache_inserts_total";
/// Entries removed, by `cause` ([`SIZE_LABEL`], [`EXPIRY_LABEL`], [`KEY_CHANGE_LABEL`]).
pub const EVICTIONS: &str = "mokeql_jwt_verified_token_cache_evictions_total";
/// Entries held now.
pub const ENTRIES: &str = "mokeql_jwt_verified_token_cache_entries";
/// The weighed size of the entries held now, in bytes.
pub const WEIGHED_BYTES: &str = "mokeql_jwt_verified_token_cache_weighed_bytes";
/// The byte caps of the caches, added up.
pub const MAX_BYTES: &str = "mokeql_jwt_verified_token_cache_max_bytes";

/// The label of an eviction to keep under the byte cap (or a new entry
/// turned away for it).
pub const SIZE_LABEL: &str = r#"{cause="size"}"#;
/// The label of an eviction at the end of an entry's lifetime.
pub const EXPIRY_LABEL: &str = r#"{cause="expiry"}"#;
/// The label of entries dropped because the keys changed.
pub const KEY_CHANGE_LABEL: &str = r#"{cause="key_change"}"#;

/// The content type of [`write_prometheus`]'s text.
pub const CONTENT_TYPE: &str = "text/plain; version=0.0.4; charset=utf-8";

/// Appends the node's totals to `out`.
pub fn write_prometheus(out: &mut String) {
    render(&stats(), out);
}

/// Appends `stats` to `out`, one family of samples per metric.
pub fn render(stats: &Stats, out: &mut String) {
    family(
        out,
        HITS,
        "counter",
        "JWTs served from the verified-token cache.",
        &[("", stats.hits)],
    );
    family(
        out,
        MISSES,
        "counter",
        "JWTs looked up in the verified-token cache and verified in full.",
        &[("", stats.misses)],
    );
    family(
        out,
        INSERTS,
        "counter",
        "Verified JWTs stored in the verified-token cache.",
        &[("", stats.inserts)],
    );
    family(
        out,
        EVICTIONS,
        "counter",
        "Verified-token cache entries removed, by cause.",
        &[
            (SIZE_LABEL, stats.evicted_size),
            (EXPIRY_LABEL, stats.evicted_expiry),
            (KEY_CHANGE_LABEL, stats.evicted_key_change),
        ],
    );
    family(
        out,
        ENTRIES,
        "gauge",
        "Entries in the verified-token cache.",
        &[("", stats.entries)],
    );
    family(
        out,
        WEIGHED_BYTES,
        "gauge",
        "Weighed size of the verified-token cache's entries, in bytes.",
        &[("", stats.weighed_bytes)],
    );
    family(
        out,
        MAX_BYTES,
        "gauge",
        "Byte cap of the verified-token cache.",
        &[("", stats.max_bytes)],
    );
}

fn family(out: &mut String, name: &str, kind: &str, help: &str, samples: &[(&str, u64)]) {
    for line in [["# HELP ", name, " ", help], ["# TYPE ", name, " ", kind]] {
        for part in line {
            out.push_str(part);
        }
        out.push('\n');
    }
    for (labels, value) in samples {
        out.push_str(name);
        out.push_str(labels);
        out.push(' ');
        out.push_str(&value.to_string());
        out.push('\n');
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The latency harness parses these lines (`ENGINE_LINES` in
    /// `crates/latency-harness/src/cache_stats.rs`): a change here changes it too.
    #[test]
    fn every_count_and_gauge_is_one_sample() {
        let stats = Stats {
            hits: 1,
            misses: 2,
            inserts: 3,
            evicted_size: 4,
            evicted_expiry: 5,
            evicted_key_change: 6,
            entries: 7,
            weighed_bytes: 8,
            max_bytes: 9,
            caches: 1,
        };
        let mut text = String::new();
        render(&stats, &mut text);
        let samples: Vec<&str> = text.lines().filter(|l| !l.starts_with('#')).collect();
        assert_eq!(
            samples,
            [
                "mokeql_jwt_verified_token_cache_hits_total 1",
                "mokeql_jwt_verified_token_cache_misses_total 2",
                "mokeql_jwt_verified_token_cache_inserts_total 3",
                r#"mokeql_jwt_verified_token_cache_evictions_total{cause="size"} 4"#,
                r#"mokeql_jwt_verified_token_cache_evictions_total{cause="expiry"} 5"#,
                r#"mokeql_jwt_verified_token_cache_evictions_total{cause="key_change"} 6"#,
                "mokeql_jwt_verified_token_cache_entries 7",
                "mokeql_jwt_verified_token_cache_weighed_bytes 8",
                "mokeql_jwt_verified_token_cache_max_bytes 9",
            ]
        );
    }

    #[test]
    fn every_family_has_its_help_and_type_first() {
        let mut text = String::new();
        render(&Stats::default(), &mut text);
        let lines: Vec<&str> = text.lines().collect();
        for name in [
            HITS,
            MISSES,
            INSERTS,
            EVICTIONS,
            ENTRIES,
            WEIGHED_BYTES,
            MAX_BYTES,
        ] {
            let at = lines
                .iter()
                .position(|l| l.starts_with(&format!("# HELP {name} ")))
                .unwrap_or_else(|| panic!("no HELP for {name}"));
            let kind = if name.ends_with("_total") {
                "counter"
            } else {
                "gauge"
            };
            assert_eq!(lines[at + 1], format!("# TYPE {name} {kind}"));
            assert!(lines[at + 2].starts_with(name), "{}", lines[at + 2]);
        }
    }
}
