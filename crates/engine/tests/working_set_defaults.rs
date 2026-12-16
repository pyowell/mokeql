//! Opt-in single-node sizing exercise. See ADR 0029's #299 note.
#![cfg(all(target_os = "linux", feature = "postgres-leases"))]

#[path = "../../../scripts/working-set-defaults/mod.rs"]
mod sizing;
