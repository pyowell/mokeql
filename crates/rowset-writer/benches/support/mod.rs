//! Shared by the benches and the tests: the recorded inputs, their shapes,
//! the variants of ADR 0014's benchmark, and the `value_tree` variant
//! (today's path).

#![allow(dead_code)] // each bench uses only part of it

pub mod inputs;
pub mod value_tree;
pub mod variants;
