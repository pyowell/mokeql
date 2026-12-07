//! Shared by the benches and the tests: the recorded inputs, their shapes,
//! and the `value_tree` variant (today's path).
//!
//! Step 2 variants (#83: serde_json with `RawValue`, sonic-rs, simd-json) join
//! as more entries of `Variant` in the benches, on the same `INPUTS`.

#![allow(dead_code)] // each bench uses only part of it

pub mod inputs;
pub mod value_tree;
