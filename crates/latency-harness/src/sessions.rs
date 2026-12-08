//! Generated sessions: the open loop's many clients, made from the
//! workload's seed instead of listed one by one.
//!
//! Session `i` (from 0) is called `session-<i>`, which is its JWT's `sub`.
//! Its role is drawn from the workload's `open_loop.roles` with a Zipf
//! spread (role `k`, from 0, weighs `1 / (k + 1)^s`), and each of that
//! role's session variables draws its own value. Every draw is a hash of
//! the seed, `i` and a slot, so the same seed gives the same sessions, and
//! the same tokens, in any order and on any machine.

#![allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    reason = "hashes reduced to indices, offsets and shares, all far below the limits"
)]

use std::collections::BTreeMap;

use anyhow::Context;
use reqwest::header::HeaderValue;

use crate::draw::{mix, token};
use crate::workload::{Jwt, OpenLoop, Pick, User};

/// Makes sessions; cheap to share between tasks.
#[derive(Debug, Clone)]
pub struct Sessions {
    seed: u64,
    open_loop: OpenLoop,
    /// The roles' cumulative shares, the last one 1.
    cumulative: Vec<f64>,
}

impl Sessions {
    pub fn new(open_loop: &OpenLoop, seed: u64) -> Self {
        let weights: Vec<f64> = (0..open_loop.roles.len())
            .map(|k| 1.0 / ((k + 1) as f64).powf(open_loop.zipf_exponent))
            .collect();
        let total: f64 = weights.iter().sum();
        let mut sum = 0.0;
        let mut cumulative: Vec<f64> = weights
            .iter()
            .map(|w| {
                sum += w / total;
                sum
            })
            .collect();
        if let Some(last) = cumulative.last_mut() {
            *last = 1.0;
        }
        Self {
            seed,
            open_loop: open_loop.clone(),
            cumulative,
        }
    }

    /// Each role's expected share of the sessions, in `roles` order.
    pub fn shares(&self) -> Vec<f64> {
        let mut previous = 0.0;
        self.cumulative
            .iter()
            .map(|&c| {
                let share = c - previous;
                previous = c;
                share
            })
            .collect()
    }

    /// Session `index`: its name, role and session-variable values.
    pub fn user(&self, index: u64) -> User {
        let role = self.role_index(index);
        let spec = &self.open_loop.roles[role];
        let session_variables: BTreeMap<String, serde_json::Value> = spec
            .session_variables
            .iter()
            .enumerate()
            .map(|(slot, (name, pick))| {
                let h = self.hash(index, slot as u64 + 1);
                let value = match pick {
                    Pick::Range { from, to } => {
                        // `to - from + 1` fits in u64 for any i64 pair.
                        let span = to.wrapping_sub(*from) as u64 + 1;
                        let offset = if span == 0 { h } else { h % span };
                        serde_json::Value::from(from.wrapping_add(offset as i64))
                    }
                    Pick::Values { values } => values[(h % values.len() as u64) as usize].clone(),
                };
                (name.clone(), value)
            })
            .collect();
        User {
            name: format!("session-{index}"),
            role: spec.role.clone(),
            session_variables,
        }
    }

    /// The index in `roles` of session `index`'s role.
    pub fn role_index(&self, index: u64) -> usize {
        let u = unit(self.hash(index, 0));
        self.cumulative
            .iter()
            .position(|&c| u < c)
            .unwrap_or(self.cumulative.len() - 1)
    }

    /// `Bearer <JWT>` of session `index`.
    pub fn bearer(&self, jwt: &Jwt, index: u64) -> anyhow::Result<HeaderValue> {
        let user = self.user(index);
        let token = token(jwt, &user)?;
        HeaderValue::try_from(format!("Bearer {token}"))
            .with_context(|| format!("{}: the token is not a header value", user.name))
    }

    fn hash(&self, index: u64, slot: u64) -> u64 {
        // A different first constant from `draw`'s, so a session's draws
        // and a request's never line up.
        mix(mix(mix(self.seed ^ 0x5e55_1011) ^ index) ^ slot)
    }
}

/// A hash as a number in `[0, 1)`.
pub fn unit(h: u64) -> f64 {
    (h >> 11) as f64 / (1_u64 << 53) as f64
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    fn open_loop() -> OpenLoop {
        serde_json::from_value(serde_json::json!({
            "sessions": 1000,
            "rate_per_session": 0.1,
            "engine_cores": "all",
            "roles": [
                {"role": "artist", "session_variables": {"x-mokeql-artist-id": {"from": 1, "to": 22}}},
                {"role": "genre", "session_variables": {"x-mokeql-genre-id": {"values": [1, 2, 3]}}},
                {"role": "album", "session_variables": {
                    "x-mokeql-album-id": {"from": 1, "to": 347},
                    "x-mokeql-genre-id": {"from": 1, "to": 25}
                }}
            ]
        }))
        .unwrap()
    }

    fn jwt() -> Jwt {
        serde_json::from_value(serde_json::json!({"hs256_key": "k", "claims_namespace": "claims"}))
            .unwrap()
    }

    fn tokens(sessions: &Sessions, n: u64) -> Vec<String> {
        (0..n)
            .map(|i| {
                sessions
                    .bearer(&jwt(), i)
                    .unwrap()
                    .to_str()
                    .unwrap()
                    .to_string()
            })
            .collect()
    }

    #[test]
    fn every_session_has_its_own_token() {
        let sessions = Sessions::new(&open_loop(), 134);
        let all = tokens(&sessions, 2_000);
        let distinct: HashSet<&String> = all.iter().collect();
        assert_eq!(distinct.len(), all.len());
    }

    #[test]
    fn the_same_seed_gives_the_same_tokens_in_any_order() {
        let a = Sessions::new(&open_loop(), 134);
        let b = Sessions::new(&open_loop(), 134);
        let forward = tokens(&a, 300);
        let backward: Vec<String> = (0..300)
            .rev()
            .map(|i| b.bearer(&jwt(), i).unwrap().to_str().unwrap().to_string())
            .collect();
        assert_eq!(forward, backward.into_iter().rev().collect::<Vec<_>>());
        let other = Sessions::new(&open_loop(), 135);
        let users_a: Vec<User> = (0..300).map(|i| a.user(i)).collect();
        let users_other: Vec<User> = (0..300).map(|i| other.user(i)).collect();
        assert_ne!(
            serde_json::to_value(users_a).unwrap(),
            serde_json::to_value(users_other).unwrap()
        );
    }

    #[test]
    fn claims_decode_under_the_workload_key() {
        let sessions = Sessions::new(&open_loop(), 134);
        let mut validation = jsonwebtoken::Validation::new(jsonwebtoken::Algorithm::HS256);
        validation.set_required_spec_claims(&["exp", "sub"]);
        for i in [0, 1, 17, 999] {
            let bearer = sessions.bearer(&jwt(), i).unwrap();
            let token = bearer.to_str().unwrap().strip_prefix("Bearer ").unwrap();
            let decoded = jsonwebtoken::decode::<serde_json::Value>(
                token,
                &jsonwebtoken::DecodingKey::from_secret(b"k"),
                &validation,
            )
            .unwrap();
            let user = sessions.user(i);
            assert_eq!(decoded.claims["sub"], format!("session-{i}"));
            let claims = &decoded.claims["claims"];
            assert_eq!(claims["x-mokeql-default-role"], user.role.as_str());
            assert_eq!(
                claims["x-mokeql-allowed-roles"],
                serde_json::json!([user.role])
            );
            for (name, value) in &user.session_variables {
                assert_eq!(&claims[name], value, "{name}");
            }
            assert!(
                jsonwebtoken::decode::<serde_json::Value>(
                    token,
                    &jsonwebtoken::DecodingKey::from_secret(b"another key"),
                    &validation,
                )
                .is_err()
            );
        }
    }

    #[test]
    fn values_stay_in_their_range_or_set_and_vary() {
        let sessions = Sessions::new(&open_loop(), 7);
        let mut artists = HashSet::new();
        for i in 0..5_000 {
            let user = sessions.user(i);
            match user.role.as_str() {
                "artist" => {
                    let v = user.session_variables["x-mokeql-artist-id"]
                        .as_i64()
                        .unwrap();
                    assert!((1..=22).contains(&v));
                    artists.insert(v);
                }
                "genre" => {
                    let v = user.session_variables["x-mokeql-genre-id"]
                        .as_i64()
                        .unwrap();
                    assert!([1, 2, 3].contains(&v));
                }
                "album" => {
                    let album = user.session_variables["x-mokeql-album-id"]
                        .as_i64()
                        .unwrap();
                    let genre = user.session_variables["x-mokeql-genre-id"]
                        .as_i64()
                        .unwrap();
                    assert!((1..=347).contains(&album) && (1..=25).contains(&genre));
                }
                other => panic!("role {other}"),
            }
        }
        assert_eq!(artists.len(), 22, "every value is drawn");
    }

    /// With exponent 1 and 10 roles, the largest has 1 / H(10), about a
    /// third of the sessions (spec 02, "The fleet workload").
    #[test]
    fn roles_follow_the_zipf_spread() {
        let mut ol = open_loop();
        ol.roles = (0..10)
            .map(|k| {
                serde_json::from_value(
                    serde_json::json!({"role": format!("r{k}"), "session_variables": {}}),
                )
                .unwrap()
            })
            .collect();
        let sessions = Sessions::new(&ol, 1);
        let shares = sessions.shares();
        let harmonic: f64 = (1..=10).map(|k| 1.0 / f64::from(k)).sum();
        assert!((shares[0] - 1.0 / harmonic).abs() < 1e-12);
        assert!((shares[9] - 0.1 / harmonic).abs() < 1e-12);
        assert!((shares.iter().sum::<f64>() - 1.0).abs() < 1e-12);
        let n = 100_000;
        let mut counts = [0_u32; 10];
        for i in 0..n {
            counts[sessions.role_index(i)] += 1;
        }
        for (k, &count) in counts.iter().enumerate() {
            let expected = shares[k] * n as f64;
            // Five standard deviations of a binomial count.
            let sd = (expected * (1.0 - shares[k])).sqrt();
            assert!(
                (f64::from(count) - expected).abs() < 5.0 * sd,
                "role {k}: {count} against {expected}"
            );
        }
        assert!(counts[0] > 33_000 && counts[0] < 35_300, "{counts:?}");
    }
}
