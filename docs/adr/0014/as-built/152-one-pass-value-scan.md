# As built: each row value checked once, its bytes found as it is (serde_json 1.0.157)

Under [ADR 0014: serialize straight from RowSet](../../0014-serialize-straight-from-rowset.md), ticket [#152](https://github.com/pyowell/mokeql/issues/152). This builds on the step 2 decode of [#88](88-raw-leaf-passthrough.md) and changes no upstream file. The `Cargo.lock` is unchanged: serde_json stays at 1.0.150. The decode is ready for 1.0.157, which is measured below.

## Why

serde_json 1.0.157 checks a borrowed `&RawValue` a second time after reading it (`RawValue::from_borrowed` scans the value again, for its private-token check, RUSTSEC-2026-0649 and RUSTSEC-2026-0650). Step 2 read every column value as a `&RawValue`, so on 1.0.157 each value was scanned twice. The old decode also checked each value as UTF-8 on its own (`from_slice` with `&RawValue`), and a relationship's `RowSet` was checked a second time when the writer reached it.

## What was built

**A scan in place of the serde decode** (`crates/rowset-writer/src/members.rs`, MokeQL's own). `Scan` reads the text once, front to back, in safe Rust. It checks each value as JSON as strictly as serde_json skips one:

- no leading zeros;
- digits after a `.` and after an exponent;
- no trailing commas;
- keys that are strings;
- only JSON's escapes, with any four hex digits after `u`, a lone surrogate too, as serde_json takes them in a value it does not parse;
- no control characters in strings;
- any depth, followed with a stack rather than recursion, as serde_json's skip has no limit either.

The scan knows where a value ends when it reaches its end, so each leaf is the range it just read: there is no second read and no stepping back over punctuation. Strings are skipped eight bytes at a time (a `u64` word, as serde_json skips them), with no `unsafe`.

- A key with an escape is unescaped by serde_json (`from_slice` of the key with its quotes), which refuses a lone surrogate in a key as before.
- The body is checked as UTF-8 once, up front. A relationship's `RowSet` is a value of that body, so the writer scans it as bytes when it reaches it, without a deserializer or a second UTF-8 check.
- Debug builds, so every test, check each leaf the scan finds with serde_json: it must read the range as one value.

**What it accepts** is what the serde decode accepted:

- an array of `RowSet` objects, each with `rows` null or an array of objects and `aggregates` null or an object;
- `groups` refused unless null;
- a member given twice refused;
- other members checked and skipped;
- in a relationship, the last of two `rows` kept.

What it refuses goes to the typed decode, as before (`execute`, `query_post_raw`).

**The private token.** serde_json 1.0.157 refuses a `&RawValue` holding its private key `$serde_json::private::RawValue`. The scan does not read values as `&RawValue`. So both decodes first look for the token anywhere in the text, as written or with `\uXXXX` escapes: one pass that looks for `$` and `\` 64 bytes at a time. A body that may hold the token is refused, and the typed decode reads it.

**The prototype** (`raw.rs`, feature `prototype`). `raw::decode` and `raw::decode_rowset` use the same scan, with leaves made by `FromText`. The benches' `raw_borrowed` and `raw_owned` variants, which were `&RawValue` and `Box<RawValue>` read through serde (#83), are now `&str` and `Box<str>` made from the scan's ranges.

## Measured

Instruction counts, `cargo xtask bench-gate` (iai-callgrind). The base is main at the merge base, with serde_json 1.0.150, and both heads are compared against the same saved baseline.

**B: this change, `Cargo.lock` unchanged (serde_json 1.0.150).** The full gate passed. Every `iai_*` bench is within +3%; the largest increase is +0.66%, in `iai_mcp_decode` read_call miss.

| `iai_rowset_write` | reference_50 | track_1000 | wide_10000 |
|---|---|---|---|
| step2 | −25.9% | −25.5% | −26.6% |
| raw_borrowed | −24.9% | −27.6% | −28.2% |
| raw_owned | −23.9% | −25.1% | −25.5% |
| write, step1, sonic_lazy, simd_tape | within ±0.1% | within ±0.03% | within ±0.03% |

**A: this change with serde_json 1.0.157**, `iai_rowset_write` only:

| `iai_rowset_write` | reference_50 | track_1000 | wide_10000 |
|---|---|---|---|
| step2 | −25.9% | −25.5% | −26.6% |
| raw_borrowed | −24.9% | −27.6% | −28.2% |
| raw_owned | −23.9% | −25.1% | −25.5% |
| write, step1, sonic_lazy, simd_tape | within ±0.2% | within ±0.06% | within ±0.07% |

Two earlier versions were measured and dropped. Both were built on serde: each value was read as `IgnoredAny`, and its end was found by stepping back from the next key. The first cost step2 +13% to +15% and the raw variants +5% to +11% against main. The second, with the relationship rows read as bytes and fast paths for the step back, still cost +7% to +10% on `reference_50`: its per-value and per-relationship bookkeeping outweighed what it saved on 50 small rows.

## Tests

`tests/value_bounds.rs`. Every leaf of both decodes must be the bytes serde_json's `&RawValue` read gives, around:

- escapes, nested values and whitespace anywhere;
- the last column of a row, and empty rows;
- keys with escapes;
- several `RowSet`s, aggregates and other members;
- relationships, written through `write_response`.

Bodies the old path refused are refused, and so are bodies that hold the token, plain, escaped or mixed, at every offset from 0 to 139. 37 invalid values, each one serde_json refuses as a value, are refused in three positions each, and 15 valid ones pass through as written.

Changed expectations: none in the existing tests. The benches' `raw_borrowed` and `raw_owned` leaves are `&str` and `Box<str>` instead of `&RawValue` and `Box<RawValue>`, made by the scan, not read through serde.
