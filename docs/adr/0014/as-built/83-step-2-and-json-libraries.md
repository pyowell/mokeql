# As built: step 2 and the JSON libraries, measured on the rowset_write bench

Under [ADR 0014: serialize straight from RowSet](../../0014-serialize-straight-from-rowset.md), ticket [#83](https://github.com/pyowell/mokeql/issues/83): the micro half of the benchmark that gates step 2 ([#88](https://github.com/pyowell/mokeql/issues/88)) and any faster JSON library. Nothing on the request path changed, so no `cargo xtask bench` run was made. The writer and its bench are [As built: crates/rowset-writer](77-rowset-writer.md).

## What was built

Prototypes behind the `prototype` cargo feature of `crates/rowset-writer`. No upstream file changed except `Cargo.lock`. The crate's tests and benches turn the feature on through a dev-dependency on the crate itself, so `cargo check` and `cargo clippy --all-targets` in `cargo xtask pr` cover them. A normal build of the crate does not include them.

- `rowset_writer::raw`: `RawRowSet<'a, L>` and `RawRow<'a, L>`. A row is its columns in the connector's order, as `(name, leaf)` pairs in one `Vec` that is searched in order. A name is borrowed from the body unless it has an escape. The leaf type `L` is the decoder's. `write_raw::<D: Decoder>` is the writer's raw-row path: a column's leaf is copied to the response untouched, and a relationship's leaf is decoded into raw rows (`D::rowset`) when the writer reaches it. The decode goes through serde, so any library with a serde deserializer and a raw value type fills the same rows.
- `rowset_writer::tape`: the writer over a simd-json tape (`simd_json::to_tape`). It walks the flat node array directly, finds columns by scanning keys, and writes each leaf again with serde_json (strings escaped, numbers formatted), because simd-json rewrites its input while decoding and keeps no raw bytes.
- `benches/support/variants.rs`: the six ways a response is made, shared by the three bench targets and the tests:

| variant | decode | leaf | write |
| --- | --- | --- | --- |
| `step1` | serde_json into `Vec<RowSet>` | `serde_json::Value` | `rowset_writer::write` |
| `raw_borrowed` | serde_json into raw rows | `&RawValue`, borrowed from the body | raw-row path |
| `raw_owned` | serde_json into raw rows | `Box<RawValue>` (the ADR's fallback) | raw-row path |
| `sonic_lazy` | sonic-rs `=0.5.12` into raw rows | `sonic_rs::LazyValue`, borrowed | raw-row path |
| `simd_tape` | simd-json `=0.19.0` tape, of a copy of the body (counted) | tape node | tape writer |
| `value_tree` | serde_json into `Vec<RowSet>` | `serde_json::Value` | today's path, ported (#77) |

The library versions are the newest on crates.io on 2026-12-07. Features are kept minimal: sonic-rs with no features, and simd-json with `runtime-detection` and `swar-number-parsing` only, without `serde_impl`.

Some features the prototypes do not cover. They write a root of rows with columns, constants, relationships and nested values without a selection, which is everything the benchmark's inputs need. Any other shape (aggregates, commands, global IDs, nested selections) is refused with an error that names the prototype. Three behaviours differ from `rowset_writer::write`, and #88 must settle them:
- In the raw path, a relationship value that is not `null` and not a `RowSet` is an error (today it is written as null). The tape path follows today's rule.
- Of two columns with the same name, both prototypes read the first (serde_json's map keeps the last).
- Raw leaves keep the connector's string escapes and number spellings, as ADR 0014 says step 2 will.

## Tests

`tests/prototypes.rs` has 6 tests:
- Every variant writes step 1's bytes, byte for byte, on all three bench inputs and on `artists_albums_tracks`, which has two levels of array relationships and a `__typename`. ndc-postgres writes JSON the way serde_json does, so passthrough changes no byte on these recorded responses.
- On a hand-written body with escapes, null relationships, `{"rows": []}`, `{"rows": null}` and nested JSON values, the outputs are the same JSON.
- A missing column, a column read twice, and no `RowSet` give step 1's error text.

The crate's 22 earlier tests are unchanged. All 28 tests pass on boat.

## Benchmark

One boat `large` sandbox (8 vCPU, AMD EPYC), `taskset -c 2` (one pinned core), release profile, mimalloc (the engine's allocator), Rust 1.94.1, 2026-12-07, one run. The inputs are #77's: `reference_50` (5.3 kB from the connector), `track_1000` (171 kB) and `wide_10000` (about 1.8 MB). Every figure is for decoding the connector's bytes and writing the response into a new buffer. The machine is shared: step 1's p50 on `reference_50` was 43.1 µs here and 36.2 µs in #77's run. So compare variants within this run, not with #77's tables.

### Time per response

Single decode-and-writes timed one by one (µs per response), built for the default x86-64 target, as the engine is:

| input | variant | samples | p50 | p99 | mean |
| --- | --- | ---: | ---: | ---: | ---: |
| reference_50 | step1 | 40,000 | 43.1 | 69.8 | 45.7 |
| reference_50 | **raw_borrowed** | 40,000 | **18.9** | **31.9** | 19.6 |
| reference_50 | raw_owned | 40,000 | 21.6 | 37.0 | 22.5 |
| reference_50 | sonic_lazy | 40,000 | 25.3 | 41.4 | 26.6 |
| reference_50 | simd_tape | 40,000 | 11.6 | 20.2 | 12.2 |
| reference_50 | value_tree | 40,000 | 85.2 | 141.3 | 92.1 |
| track_1000 | step1 | 4,000 | 1,704 | 2,513 | 1,787 |
| track_1000 | **raw_borrowed** | 4,000 | **611** | **854** | 636 |
| track_1000 | raw_owned | 4,000 | 664 | 1,038 | 746 |
| track_1000 | sonic_lazy | 4,000 | 511 | 783 | 542 |
| track_1000 | simd_tape | 4,000 | 467 | 706 | 510 |
| track_1000 | value_tree | 4,000 | 3,197 | 4,717 | 3,375 |
| wide_10000 | step1 | 400 | 22,246 | 31,120 | 22,840 |
| wide_10000 | **raw_borrowed** | 400 | **6,042** | **10,290** | 6,475 |
| wide_10000 | raw_owned | 400 | 7,286 | 13,657 | 7,915 |
| wide_10000 | sonic_lazy | 400 | 6,934 | 10,697 | 7,124 |
| wide_10000 | simd_tape | 400 | 4,756 | 6,974 | 4,905 |
| wide_10000 | value_tree | 400 | 44,539 | 58,801 | 45,713 |

Against step 1, `raw_borrowed` has these p50 and p99:
- `reference_50`: 44 % and 46 % of step 1's;
- `track_1000`: 36 % and 34 %;
- `wide_10000`: 27 % and 33 %.

criterion point estimates (µs, the middle figure of its `time:` interval) for the same runs:

| input | step1 | raw_borrowed | raw_owned | sonic_lazy | simd_tape | value_tree |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| reference_50 | 54.8 | 26.2 | 31.9 | 34.5 | 16.6 | 92.9 |
| track_1000 | 1,712 | 614 | 726 | 639 | 547 | 3,925 |
| wide_10000 | 20,420 | 5,617 | 6,117 | 6,551 | 4,973 | 40,816 |

sonic-rs chooses its SIMD code when it is compiled. At the default target that is SSE2, whereas simd-json picks AVX2 at run time. So the same bench was run once more with `RUSTFLAGS="-C target-cpu=x86-64-v3"` (AVX2), single decode-and-writes, p50 / p99 in µs:

| input | step1 | raw_borrowed | raw_owned | sonic_lazy | simd_tape |
| --- | ---: | ---: | ---: | ---: | ---: |
| reference_50 | 45.1 / 72.4 | 20.0 / 40.8 | 35.4 / 56.1 | 42.4 / 60.2 | 18.2 / 29.3 |
| track_1000 | 1,561 / 2,245 | 522 / 941 | 569 / 915 | 501 / 743 | 447 / 651 |
| wide_10000 | 20,104 / 30,869 | 5,274 / 8,973 | 6,524 / 11,093 | 6,506 / 10,963 | 4,855 / 6,912 |

With AVX2, sonic-rs is no better than at the default target on `reference_50` (42.4 µs p50, against 20.0 for `raw_borrowed`). On `track_1000` it is lower than `raw_borrowed` at both percentiles (501 / 743 against 522 / 941 µs).

### Instructions

Instruction counts from callgrind (`iai_rowset_write`, `decode_and_write`, which joins the instruction-count gate). Every variant is in the gate, as the ticket asks, so a later change that slows a prototype by more than 3 % fails Checks; #88 can drop the variants it does not build. The `write` benches did not change: 149,760, 5,473,984 and 53,594,306 instructions.

| input | step1 | raw_borrowed | raw_owned | sonic_lazy | simd_tape |
| --- | ---: | ---: | ---: | ---: | ---: |
| reference_50 | 555,156 | 321,862 | 349,674 | 372,937 | 228,674 |
| track_1000 | 17,151,758 | 7,612,136 | 8,633,650 | 7,021,194 | 7,425,123 |
| wide_10000 | 171,353,337 | 74,711,996 | 85,371,139 | 68,340,547 | 70,119,816 |

### Allocations

Allocations per response from dhat, for decoding and writing (blocks / bytes):

| input | step1 | raw_borrowed | raw_owned | sonic_lazy | simd_tape | value_tree |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| reference_50 | 613 / 97,102 | 164 / 88,232 | 414 / 92,671 | 213 / 139,824 | 17 / 110,127 | 1,715 / 186,068 |
| track_1000 | 7,707 / 3,501,054 | 1,022 / 1,213,408 | 10,022 / 1,275,221 | 1,026 / 1,725,611 | 20 / 2,242,484 | 35,392 / 7,638,314 |
| wide_10000 | 76,861 / 34,885,098 | 10,029 / 11,380,704 | 100,029 / 12,048,798 | 10,089 / 16,503,574 | 23 / 21,563,310 | 353,693 / 76,296,546 |

`raw_borrowed` makes one allocation per row (its column `Vec`) plus the output's growth. `raw_owned` adds one per value, which is why it is slower than `raw_borrowed` everywhere. `simd_tape` makes almost none: the copied body, the tape and the output.

## Verdict

The hypothesis holds: the borrowed raw-leaf variant has lower p50 and p99 than step 1 on all three inputs, `track_1000` and `wide_10000` included (above).

ADR 0014's benchmark has two halves: this micro bench, and an end-to-end run of the latency harness ("The same benchmark decides when step 2 goes ahead"). The end-to-end half needs step 2 built into `execute`, which is #88. So this verdict reads the rule as: the micro half decides whether step 2 is built, and #88's end-to-end run decides whether it merges, as #88's "Done when" already says. That is a reading of the ADR, not a change to it.

- **Step 2: go, to be built in [#88](https://github.com/pyowell/mokeql/issues/88), with the borrowed leaf (`&RawValue` into the buffered body), on serde_json.** The micro bench shows a p50 and p99 drop on the reference query and on the 1,000-row query, and no regression on the other input. Merging waits on #88's end-to-end run. On the reference query step 2 saves about 24 µs p50 against an end-to-end p50 of about 2 ms ([the baseline](../../0005/as-built/9-upstream-baseline.md)), so #88 may need more than five rounds to see it beyond the spread. `Box<RawValue>` is not needed unless the borrow cannot be carried through `execute`: it is 9 to 21 % slower at p50 than the borrowed leaf here.
- **No JSON library is adopted now, at either stage.** The ADR adopts a library when the end-to-end p50 and p99 of `reference_50` or `track_1000` drop by more than the run-to-run spread and nothing regresses beyond it. No end-to-end run of a library exists, and none can until a library is built into `execute`. So none is adopted here. What the micro half says about each:
  - **sonic-rs** beats the borrowed raw leaves on `track_1000` (p50 / p99 511 / 783 against 611 / 854 µs; with AVX2, 501 / 743 against 522 / 941). It loses on `reference_50` (25.3 against 18.9 µs p50; with AVX2, 42.4 against 20.0). Adopting it would trade a regression on the reference query for a gain on the larger one, which the ADR's "nothing regresses" condition rules out unless an end-to-end run shows the reference-query loss inside the spread. It also needs a build-flag change to get its AVX2 code. Not a candidate for #88.
  - **simd-json's tape** is the fastest variant on every input, 21 to 39 % below the borrowed raw leaves at p50 (`reference_50` 11.6 against 18.9 µs, `track_1000` 467 against 611, `wide_10000` 4,756 against 6,042). It passes the micro half. Two things keep it out of #88:
    - It is not a passthrough type. The tape borrows a rewritten copy of the body and holds parsed nodes. Carrying it through `execute`, remote joins and the pre-NDC-response plugin in place of raw rows is a larger change than #88's.
    - Its gain over #88 is small next to the end-to-end spread: about 7 µs on the reference query, about 0.4 % of the end-to-end p50, against the baseline's 8 to 31 % spread. On `track_1000` it is 144 µs p50.

    It is the candidate to measure next, after #88, as a ticket of its own with an end-to-end run on `serialize.json` (`track_1000` is where it could show).
  - **Write stage:** with raw leaves, a column's value is copied, not escaped, so no library has work to do at that stage. Only keys (escaped once, when the shape is built) and engine-made values are left to write.

Paul can overrule this technical verdict.
