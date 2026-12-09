//! The verified-token cache's own counters (ADR 0020, section 3; #166),
//! read from each node's `/metrics` when a step starts and when it ends: a
//! step's hits, misses, evictions by cause and the bytes the cache holds,
//! as the engine counted them. They stand beside the figures the run reads
//! from the JWT spans and from what it sent (`stages::StepStages`,
//! `open_loop::IdealHits`), which only bound the hit ratio.
//!
//! A node without the route (an engine before #166, or another build) gives
//! no reading, and its steps no figures.

use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::stats::median;

/// The engine's names (`metrics.rs` of the JWT crate, under `crates/auth/`,
/// whose test `every_count_and_gauge_is_one_sample` pins the same lines as
/// [`tests::the_engines_lines_parse`] here: a rename changes both).
const HITS: &str = "mokeql_jwt_verified_token_cache_hits_total";
const MISSES: &str = "mokeql_jwt_verified_token_cache_misses_total";
const INSERTS: &str = "mokeql_jwt_verified_token_cache_inserts_total";
const EVICTED_SIZE: &str = r#"mokeql_jwt_verified_token_cache_evictions_total{cause="size"}"#;
const EVICTED_EXPIRY: &str = r#"mokeql_jwt_verified_token_cache_evictions_total{cause="expiry"}"#;
const EVICTED_KEY_CHANGE: &str =
    r#"mokeql_jwt_verified_token_cache_evictions_total{cause="key_change"}"#;
const ENTRIES: &str = "mokeql_jwt_verified_token_cache_entries";
const WEIGHED_BYTES: &str = "mokeql_jwt_verified_token_cache_weighed_bytes";
const MAX_BYTES: &str = "mokeql_jwt_verified_token_cache_max_bytes";

/// How long a reading may take; a node too busy to answer gives none.
const TIMEOUT: Duration = Duration::from_secs(2);

/// The counters (from the node's start) and gauges of one reading, added
/// over the nodes read.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reading {
    pub hits: u64,
    pub misses: u64,
    pub inserts: u64,
    pub evicted_size: u64,
    pub evicted_expiry: u64,
    pub evicted_key_change: u64,
    pub entries: u64,
    pub weighed_bytes: u64,
    pub max_bytes: u64,
}

impl Reading {
    /// The samples of a `/metrics` text; `None` without the cache's.
    pub fn parse(text: &str) -> Option<Self> {
        let mut reading = Self::default();
        let mut seen = 0;
        for line in text.lines().filter(|l| !l.starts_with('#')) {
            let Some((name, value)) = line.rsplit_once(' ') else {
                continue;
            };
            let Ok(value) = value.parse::<u64>() else {
                continue;
            };
            let field = match name {
                HITS => &mut reading.hits,
                MISSES => &mut reading.misses,
                INSERTS => &mut reading.inserts,
                EVICTED_SIZE => &mut reading.evicted_size,
                EVICTED_EXPIRY => &mut reading.evicted_expiry,
                EVICTED_KEY_CHANGE => &mut reading.evicted_key_change,
                ENTRIES => &mut reading.entries,
                WEIGHED_BYTES => &mut reading.weighed_bytes,
                MAX_BYTES => &mut reading.max_bytes,
                _ => continue,
            };
            *field = value;
            seen += 1;
        }
        (seen > 0).then_some(reading)
    }

    fn add(self, other: Self) -> Self {
        Self {
            hits: self.hits + other.hits,
            misses: self.misses + other.misses,
            inserts: self.inserts + other.inserts,
            evicted_size: self.evicted_size + other.evicted_size,
            evicted_expiry: self.evicted_expiry + other.evicted_expiry,
            evicted_key_change: self.evicted_key_change + other.evicted_key_change,
            entries: self.entries + other.entries,
            weighed_bytes: self.weighed_bytes + other.weighed_bytes,
            max_bytes: self.max_bytes + other.max_bytes,
        }
    }
}

/// A client for [`read`].
pub fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(TIMEOUT)
        .build()
        .expect("a client with a timeout builds")
}

/// The nodes' readings added up; `None` when any node gave none.
pub async fn read(client: &reqwest::Client, base_urls: &[String]) -> Option<Reading> {
    let mut total = Reading::default();
    for url in base_urls {
        let response = client.get(format!("{url}/metrics")).send().await.ok()?;
        if !response.status().is_success() {
            return None;
        }
        total = total.add(Reading::parse(&response.text().await.ok()?)?);
    }
    Some(total)
}

/// One step's counts (end less start) and the gauges at its end.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct StepTokenCache {
    pub hits: u64,
    pub misses: u64,
    /// hits ÷ (hits + misses), in percent.
    pub hit_pct: Option<f64>,
    pub inserts: u64,
    pub evicted_size: u64,
    pub evicted_expiry: u64,
    pub evicted_key_change: u64,
    /// At the step's end.
    pub entries: u64,
    pub weighed_bytes: u64,
    pub max_bytes: u64,
}

impl StepTokenCache {
    pub fn between(start: &Reading, end: &Reading) -> Self {
        let hits = end.hits.saturating_sub(start.hits);
        let misses = end.misses.saturating_sub(start.misses);
        Self {
            hits,
            misses,
            hit_pct: pct(hits, hits + misses),
            inserts: end.inserts.saturating_sub(start.inserts),
            evicted_size: end.evicted_size.saturating_sub(start.evicted_size),
            evicted_expiry: end.evicted_expiry.saturating_sub(start.evicted_expiry),
            evicted_key_change: end
                .evicted_key_change
                .saturating_sub(start.evicted_key_change),
            entries: end.entries,
            weighed_bytes: end.weighed_bytes,
            max_bytes: end.max_bytes,
        }
    }

    /// The median of each figure over `steps` (one per round); the hit
    /// ratio is the median of the rounds' ratios.
    pub fn median_of<'a>(steps: impl IntoIterator<Item = &'a Self>) -> Option<Self> {
        let steps: Vec<&Self> = steps.into_iter().collect();
        let mid = |f: fn(&Self) -> u64| median_count(steps.iter().map(|s| f(s)));
        let ratios: Vec<f64> = steps.iter().filter_map(|s| s.hit_pct).collect();
        (!steps.is_empty()).then(|| Self {
            hits: mid(|s| s.hits),
            misses: mid(|s| s.misses),
            hit_pct: median(&ratios),
            inserts: mid(|s| s.inserts),
            evicted_size: mid(|s| s.evicted_size),
            evicted_expiry: mid(|s| s.evicted_expiry),
            evicted_key_change: mid(|s| s.evicted_key_change),
            entries: mid(|s| s.entries),
            weighed_bytes: mid(|s| s.weighed_bytes),
            max_bytes: mid(|s| s.max_bytes),
        })
    }
}

/// Each step's figures from the reading at the first step's start and
/// those at each step's end (`None` where a reading is missing).
pub fn steps(
    start: Option<Reading>,
    ends: impl IntoIterator<Item = Option<Reading>>,
) -> Vec<Option<StepTokenCache>> {
    let mut before = start;
    ends.into_iter()
        .map(|end| {
            let step = match (&before, &end) {
                (Some(start), Some(end)) => Some(StepTokenCache::between(start, end)),
                _ => None,
            };
            before = end;
            step
        })
        .collect()
}

#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "counts far below 2^52"
)]
fn median_count(values: impl Iterator<Item = u64>) -> u64 {
    let values: Vec<f64> = values.map(|v| v as f64).collect();
    median(&values).map_or(0, |m| m.round() as u64)
}

#[allow(clippy::cast_precision_loss, reason = "counts far below 2^52")]
fn pct(part: u64, whole: u64) -> Option<f64> {
    (whole > 0).then(|| (part as f64 / whole as f64 * 1000.0).round() / 10.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The sample lines the engine writes, as its own test pins them.
    const ENGINE_LINES: &str = r#"# HELP mokeql_jwt_verified_token_cache_hits_total JWTs served from the verified-token cache.
# TYPE mokeql_jwt_verified_token_cache_hits_total counter
mokeql_jwt_verified_token_cache_hits_total 1
mokeql_jwt_verified_token_cache_misses_total 2
mokeql_jwt_verified_token_cache_inserts_total 3
mokeql_jwt_verified_token_cache_evictions_total{cause="size"} 4
mokeql_jwt_verified_token_cache_evictions_total{cause="expiry"} 5
mokeql_jwt_verified_token_cache_evictions_total{cause="key_change"} 6
mokeql_jwt_verified_token_cache_entries 7
mokeql_jwt_verified_token_cache_weighed_bytes 8
mokeql_jwt_verified_token_cache_max_bytes 9
"#;

    #[test]
    fn the_engines_lines_parse() {
        assert_eq!(
            Reading::parse(ENGINE_LINES),
            Some(Reading {
                hits: 1,
                misses: 2,
                inserts: 3,
                evicted_size: 4,
                evicted_expiry: 5,
                evicted_key_change: 6,
                entries: 7,
                weighed_bytes: 8,
                max_bytes: 9,
            })
        );
    }

    #[test]
    fn a_text_without_the_caches_lines_is_no_reading() {
        assert_eq!(Reading::parse(""), None);
        assert_eq!(Reading::parse("# HELP x y\nother_total 3\n"), None);
        assert_eq!(Reading::parse("<html>not found</html>"), None);
    }

    fn reading(hits: u64, misses: u64, evicted_size: u64, weighed_bytes: u64) -> Reading {
        Reading {
            hits,
            misses,
            inserts: misses,
            evicted_size,
            weighed_bytes,
            max_bytes: 1_000,
            ..Reading::default()
        }
    }

    #[test]
    fn a_steps_figures_are_its_ends_less_its_start() {
        let figures = steps(
            Some(reading(10, 10, 0, 100)),
            [
                Some(reading(40, 20, 5, 900)),
                None,
                Some(reading(100, 50, 5, 1_000)),
                Some(reading(100, 50, 5, 1_000)),
            ],
        );
        let first = figures[0].clone().unwrap();
        assert_eq!((first.hits, first.misses, first.inserts), (30, 10, 10));
        assert_eq!(first.hit_pct, Some(75.0));
        assert_eq!(
            (first.evicted_size, first.weighed_bytes, first.max_bytes),
            (5, 900, 1_000)
        );
        // No reading at the second step's end: neither it nor the next has
        // figures.
        assert_eq!(figures[1], None);
        assert_eq!(figures[2], None);
        let idle = figures[3].clone().unwrap();
        assert_eq!((idle.hits, idle.misses, idle.hit_pct), (0, 0, None));
        assert_eq!(steps(None, [Some(reading(1, 1, 0, 0))]), [None]);
    }

    #[test]
    fn the_rounds_median_is_each_figures() {
        let step = |hits: u64, misses: u64, evicted_size: u64| {
            StepTokenCache::between(
                &Reading::default(),
                &reading(hits, misses, evicted_size, 500),
            )
        };
        let rounds = [step(10, 90, 0), step(50, 50, 7), step(80, 20, 3)];
        let level = StepTokenCache::median_of(&rounds).unwrap();
        assert_eq!((level.hits, level.misses, level.evicted_size), (50, 50, 3));
        assert_eq!(level.hit_pct, Some(50.0));
        assert_eq!(StepTokenCache::median_of(&[]), None);
    }

    /// A node answering `/metrics`, and one answering 404.
    #[tokio::test]
    async fn the_nodes_readings_add_up_and_a_node_without_the_route_gives_none() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        async fn serve(status: &'static str, body: &'static str) -> String {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}", listener.local_addr().unwrap());
            tokio::spawn(async move {
                while let Ok((mut stream, _)) = listener.accept().await {
                    let mut buffer = [0_u8; 4096];
                    let _ = stream.read(&mut buffer).await;
                    let response = format!(
                        "HTTP/1.1 {status}\r\ncontent-type: text/plain\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(response.as_bytes()).await;
                }
            });
            url
        }
        let a = serve("200 OK", ENGINE_LINES).await;
        let b = serve("200 OK", ENGINE_LINES).await;
        let missing = serve("404 Not Found", "").await;
        let client = client();
        let both = read(&client, &[a.clone(), b]).await.unwrap();
        assert_eq!((both.hits, both.max_bytes), (2, 18));
        assert_eq!(read(&client, &[a, missing]).await, None);
    }
}
