//! Draws: what each sending of a request carries when the workload has
//! [users](crate::workload::User) or [drawn variables](crate::workload::Draw).
//!
//! The `n`th sending (from 0) of request `r` takes its user and each drawn
//! value from a hash of the workload's seed, `r`, `n` and the slot (the user
//! is slot 0, the drawn variables slots 1, 2, ... in name order). So the
//! order is fixed by the seed: the same for every run, every worker count
//! and every engine, whichever worker happens to send the `n`th sending.
//! Sendings are counted per request over the warm-up and the measured phase
//! together.
//!
//! A drawn variable with `fresh` sends, on exactly one sending in `one_in`
//! (those with `n % one_in == one_in - 1`), an integer that no other sending
//! of the run sent: `from + run * FRESH_STRIDE + n / one_in`. `run` is the
//! run's index in its profile, so the runs that share an engine never repeat
//! one either.
//!
//! [`hit_rates`] replays the draws to tell how often a cache would hit, for
//! the keys of ADR 0015's normalized-query cache and plan cache.

use std::collections::{BTreeMap, HashSet};

use anyhow::{Context, ensure};
use serde::Serialize;
use serde_json::Value;

use crate::workload::{Jwt, Request, User, Workload};

/// How far apart the fresh values of two runs start.
pub const FRESH_STRIDE: u64 = 1 << 24;

/// The runs of one profile that get fresh values of their own.
pub const MAX_RUNS: u64 = 64;

/// The largest `fresh.from` whose fresh values all fit a GraphQL `Int`.
/// Every fresh value of a draw lies in `from..from + FRESH_SPAN`.
pub const FRESH_SPAN: i64 = 1 << 30;

/// `i32::MAX - MAX_RUNS * FRESH_STRIDE`, checked by a test.
pub const FRESH_FROM_MAX: i64 = 0x7fff_ffff - (1 << 30);

/// What one drawn variable sends.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Choice {
    /// The value at this index of its `values`.
    Set(usize),
    /// A fresh integer.
    Fresh(i64),
}

/// What one sending of a request carries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sending {
    /// The index of its user, when the workload has users.
    pub user: Option<usize>,
    /// One choice per drawn variable, in name order.
    pub choices: Vec<Choice>,
}

/// The `n`th sending (from 0) of `workload.requests[request]`, in run `run`.
pub fn draw(workload: &Workload, request: usize, n: u64, run: u64) -> Sending {
    let user = workload.user_of(&workload.requests[request]).or_else(|| {
        (!workload.users.is_empty())
            .then(|| pick(workload.seed, request, n, 0, workload.users.len()))
    });
    let choices = workload.requests[request]
        .draw
        .values()
        .enumerate()
        .map(|(k, d)| match d.fresh {
            Some(f) if n % f.one_in == f.one_in - 1 => {
                // Below 2^30, so it fits.
                let offset = (run % MAX_RUNS) * FRESH_STRIDE + (n / f.one_in) % FRESH_STRIDE;
                Choice::Fresh(f.from + i64::try_from(offset).unwrap_or(0))
            }
            _ => Choice::Set(pick(workload.seed, request, n, k + 1, d.values.len())),
        })
        .collect();
    Sending { user, choices }
}

/// The request's variables for `sending`: its fixed `variables` with the
/// drawn ones set on top.
pub fn variables(request: &Request, sending: &Sending) -> Option<Value> {
    if request.draw.is_empty() {
        return request.variables.clone();
    }
    let mut out = match &request.variables {
        Some(Value::Object(fixed)) => fixed.clone(),
        _ => serde_json::Map::new(),
    };
    for ((name, d), choice) in request.draw.iter().zip(&sending.choices) {
        let value = match *choice {
            Choice::Set(i) => d.values[i].clone(),
            Choice::Fresh(v) => v.into(),
        };
        out.insert(name.clone(), value);
    }
    Some(Value::Object(out))
}

/// splitmix64's finalizer: a well-mixed 64-bit hash of `x`.
pub(crate) fn mix(x: u64) -> u64 {
    let mut z = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

/// An index below `len`, fixed by the seed, the request, the sending and the
/// slot.
fn pick(seed: u64, request: usize, n: u64, slot: usize, len: usize) -> usize {
    let h = mix(mix(mix(mix(seed) ^ request as u64) ^ n) ^ slot as u64);
    // The modulo's bias is below len / 2^64.
    usize::try_from(h % len as u64).unwrap_or(0)
}

/// The JWT `user` sends: `sub` is the user's name, the claims namespace
/// holds the role claims (the user's role, as default and only allowed
/// role) and the user's session variables, and it expires in 2100.
pub fn token(jwt: &Jwt, user: &User) -> anyhow::Result<String> {
    let mut claims = serde_json::Map::new();
    claims.insert(
        mokeql_brand::JWT_DEFAULT_ROLE_CLAIM.into(),
        user.role.clone().into(),
    );
    claims.insert(
        mokeql_brand::JWT_ALLOWED_ROLES_CLAIM.into(),
        Value::Array(vec![user.role.clone().into()]),
    );
    for (name, value) in &user.session_variables {
        claims.insert(name.clone(), value.clone());
    }
    let mut body = serde_json::Map::new();
    body.insert("sub".into(), user.name.clone().into());
    body.insert("iat".into(), 1_700_000_000_u64.into());
    body.insert("exp".into(), 4_102_444_800_u64.into());
    body.insert(jwt.claims_namespace.clone(), Value::Object(claims));
    jsonwebtoken::encode(
        &jsonwebtoken::Header::new(jsonwebtoken::Algorithm::HS256),
        &body,
        &jsonwebtoken::EncodingKey::from_secret(jwt.hs256_key.as_bytes()),
    )
    .with_context(|| format!("could not sign the JWT of user {}", user.name))
}

/// How often a cache with one key would hit on one request's sendings.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct KeyHits {
    /// How many keys the fixed sets allow; `None` when fresh values make
    /// the keys unbounded.
    pub keys_in_sets: Option<u64>,
    /// Distinct keys among the sendings.
    pub distinct: u64,
    /// Sendings whose key an earlier sending had: hits of an unbounded
    /// cache that started empty.
    pub hits: u64,
    /// `hits` over the sendings.
    pub hit_rate: f64,
    /// The hit rate once every key of the fixed sets is in the cache: 1,
    /// less the share of sendings with a fresh value.
    pub steady_hit_rate: f64,
}

/// Both keys' hits on one request's first `sendings` sendings.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RequestHits {
    pub request: String,
    pub sendings: u64,
    /// ADR 0015's normalized-query cache: role, operation name, query text
    /// and variable values. A request has one text and one operation name,
    /// so the key varies with the role and the values.
    pub role_text_values: KeyHits,
    /// ADR 0015's plan cache: every session variable (the role among them)
    /// and the query, which here varies with the variable values.
    pub session_variables_query: KeyHits,
}

/// Replays the first `sendings` sendings of each request in run 0, and
/// counts the hits each key would see.
#[allow(
    clippy::cast_precision_loss,
    reason = "a rate of counts far below 2^52"
)]
pub fn hit_rates(workload: &Workload, sendings: u64) -> anyhow::Result<Vec<RequestHits>> {
    ensure!(sendings > 0, "no sendings to count");
    let sessions: Vec<String> = workload
        .users
        .iter()
        .map(|u| {
            let mut all: BTreeMap<&str, Value> = u
                .session_variables
                .iter()
                .map(|(k, v)| (k.as_str(), v.clone()))
                .collect();
            all.insert(mokeql_brand::ROLE_SESSION_VARIABLE, u.role.clone().into());
            serde_json::to_string(&all)
        })
        .collect::<Result<_, _>>()?;
    let roles: HashSet<&str> = workload.users.iter().map(|u| u.role.as_str()).collect();
    let distinct_sessions: HashSet<&str> = sessions.iter().map(String::as_str).collect();
    let mut out = Vec::new();
    for (r, request) in workload.requests.iter().enumerate() {
        let fresh_one_in = request
            .draw
            .values()
            .find_map(|d| d.fresh.map(|f| f.one_in));
        let in_sets: u64 = request
            .draw
            .values()
            .map(|d| d.values.len() as u64)
            .product();
        let bounded = |who: usize| fresh_one_in.is_none().then(|| in_sets * who.max(1) as u64);
        let steady = fresh_one_in.map_or(1.0, |m| 1.0 - 1.0 / m as f64);
        let mut by_role = Counter::default();
        let mut by_session = Counter::default();
        for n in 0..sendings {
            let s = draw(workload, r, n, 0);
            let role = s.user.map(|u| workload.users[u].role.as_str());
            let session = s.user.map(|u| sessions[u].as_str());
            by_role.see((role, s.choices.clone()));
            by_session.see((session, s.choices));
        }
        out.push(RequestHits {
            request: request.name.clone(),
            sendings,
            role_text_values: by_role.finish(bounded(roles.len()), steady),
            session_variables_query: by_session.finish(bounded(distinct_sessions.len()), steady),
        });
    }
    Ok(out)
}

#[derive(Default)]
struct Counter<'a> {
    seen: HashSet<(Option<&'a str>, Vec<Choice>)>,
    sendings: u64,
    hits: u64,
}

impl<'a> Counter<'a> {
    fn see(&mut self, key: (Option<&'a str>, Vec<Choice>)) {
        self.sendings += 1;
        if !self.seen.insert(key) {
            self.hits += 1;
        }
    }

    #[allow(
        clippy::cast_precision_loss,
        reason = "a rate of counts far below 2^52"
    )]
    fn finish(self, keys_in_sets: Option<u64>, steady_hit_rate: f64) -> KeyHits {
        KeyHits {
            keys_in_sets,
            distinct: self.seen.len() as u64,
            hits: self.hits,
            hit_rate: self.hits as f64 / self.sendings as f64,
            steady_hit_rate,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn workload() -> Workload {
        let w: Workload = serde_json::from_value(serde_json::json!({
            "name": "w",
            "endpoint": "/graphql",
            "seed": 79,
            "requests": [
                {"name": "plain", "query": "query { a }"},
                {
                    "name": "drawn",
                    "query": "query Q($id: Int!, $limit: Int!) { a(id: $id, limit: $limit) }",
                    "variables": {"limit": 5, "kept": true},
                    "draw": {
                        "id": {"values": [10, 20, 30, 40]},
                        "limit": {"values": [100], "fresh": {"one_in": 5, "from": 1000}}
                    }
                }
            ],
            "warmup": {"seconds": 1},
            "measure": {"seconds": 1},
            "profiles": [{"name": "p", "concurrency": 1, "engine_cores": "one"}],
            "users": [
                {"name": "a1", "role": "artist", "session_variables": {"x-mokeql-artist-id": 1}},
                {"name": "a2", "role": "artist", "session_variables": {"x-mokeql-artist-id": 2}},
                {"name": "g1", "role": "genre", "session_variables": {"x-mokeql-genre-id": 1}}
            ],
            "jwt": {"hs256_key": "test-key", "claims_namespace": "claims"}
        }))
        .unwrap();
        w.check().unwrap();
        w
    }

    #[test]
    fn fresh_values_of_every_run_fit_a_graphql_int() {
        let max = i64::try_from(MAX_RUNS * FRESH_STRIDE).unwrap();
        assert_eq!(FRESH_SPAN, max);
        assert_eq!(FRESH_FROM_MAX, i64::from(i32::MAX) - max);
    }

    #[test]
    fn draws_are_fixed_by_the_seed() {
        let w = workload();
        let first: Vec<Sending> = (0..200).map(|n| draw(&w, 1, n, 0)).collect();
        let again: Vec<Sending> = (0..200).rev().map(|n| draw(&w, 1, n, 0)).collect();
        assert_eq!(first, again.into_iter().rev().collect::<Vec<_>>());
        let mut other = workload();
        other.seed = 80;
        let reseeded: Vec<Sending> = (0..200).map(|n| draw(&other, 1, n, 0)).collect();
        assert_ne!(first, reseeded);
    }

    #[test]
    fn every_user_and_value_is_drawn_about_evenly() {
        let w = workload();
        let (mut users, mut ids) = ([0_u32; 3], [0_u32; 4]);
        for n in 0..12_000 {
            let s = draw(&w, 1, n, 0);
            users[s.user.unwrap()] += 1;
            if let Choice::Set(i) = s.choices[0] {
                ids[i] += 1;
            }
        }
        // 4,000 and 3,000 expected; five standard deviations is about 270.
        assert!(users.iter().all(|&c| c.abs_diff(4_000) < 300), "{users:?}");
        assert!(ids.iter().all(|&c| c.abs_diff(3_000) < 300), "{ids:?}");
    }

    #[test]
    fn one_sending_in_one_in_is_fresh_and_never_repeats_a_value() {
        let w = workload();
        let mut seen = HashSet::new();
        for run in 0..3 {
            for n in 0..1_000 {
                let s = draw(&w, 1, n, run);
                // `limit` is the second drawn variable, by name.
                match s.choices[1] {
                    Choice::Fresh(v) => {
                        assert_eq!(n % 5, 4, "sending {n}");
                        assert!(seen.insert(v), "{v} was sent twice");
                        assert!((1000..=i64::from(i32::MAX)).contains(&v));
                    }
                    Choice::Set(i) => {
                        assert_ne!(n % 5, 4, "sending {n}");
                        assert_eq!(i, 0);
                    }
                }
            }
        }
        assert_eq!(seen.len(), 3 * 200);
    }

    #[test]
    fn requests_without_draws_send_their_variables_as_written() {
        let w = workload();
        let s = draw(&w, 0, 3, 0);
        assert!(s.choices.is_empty());
        assert!(s.user.is_some());
        assert_eq!(variables(&w.requests[0], &s), None);
    }

    #[test]
    fn drawn_values_are_set_on_top_of_the_fixed_variables() {
        let w = workload();
        let request = &w.requests[1];
        let sending = Sending {
            user: Some(0),
            choices: vec![Choice::Set(2), Choice::Fresh(1234)],
        };
        assert_eq!(
            variables(request, &sending),
            Some(serde_json::json!({"id": 30, "limit": 1234, "kept": true}))
        );
    }

    #[test]
    fn a_users_token_carries_its_role_and_session_variables() {
        let w = workload();
        let jwt = w.jwt.as_ref().unwrap();
        let token = token(jwt, &w.users[1]).unwrap();
        let mut validation = jsonwebtoken::Validation::new(jsonwebtoken::Algorithm::HS256);
        validation.set_required_spec_claims(&["exp"]);
        let decoded = jsonwebtoken::decode::<Value>(
            &token,
            &jsonwebtoken::DecodingKey::from_secret(b"test-key"),
            &validation,
        )
        .unwrap();
        assert_eq!(
            decoded.claims["claims"],
            serde_json::json!({
                "x-mokeql-default-role": "artist",
                "x-mokeql-allowed-roles": ["artist"],
                "x-mokeql-artist-id": 2
            })
        );
        assert_eq!(decoded.claims["sub"], "a2");
        let wrong = jsonwebtoken::decode::<Value>(
            &token,
            &jsonwebtoken::DecodingKey::from_secret(b"another-key"),
            &validation,
        );
        assert!(wrong.is_err());
    }

    #[test]
    fn hit_rates_count_the_keys_each_cache_would_hold() {
        let w = workload();
        let rates = hit_rates(&w, 10_000).unwrap();
        // `plain` has no drawn variables: one key per role, one per user.
        let plain = &rates[0];
        assert_eq!(plain.role_text_values.keys_in_sets, Some(2));
        assert_eq!(plain.role_text_values.distinct, 2);
        assert_eq!(plain.role_text_values.hits, 9_998);
        assert_eq!(plain.session_variables_query.keys_in_sets, Some(3));
        assert_eq!(plain.session_variables_query.distinct, 3);
        assert!((plain.role_text_values.steady_hit_rate - 1.0).abs() < f64::EPSILON);
        // `drawn` sends a fresh `limit` on 2,000 sendings: 2,000 misses, plus
        // one per key of the sets (2 roles or 3 users, times 4 ids).
        let drawn = &rates[1];
        assert_eq!(drawn.role_text_values.keys_in_sets, None);
        assert_eq!(drawn.role_text_values.distinct, 2_000 + 8);
        assert_eq!(drawn.role_text_values.hits, 10_000 - 2_008);
        assert_eq!(drawn.session_variables_query.distinct, 2_000 + 12);
        assert!((drawn.session_variables_query.steady_hit_rate - 0.8).abs() < 1e-12);
        assert!(hit_rates(&w, 0).is_err());
    }
}
