# As built: binary size, peak memory and build time, measured and ranked (#132)

Under [ADR 0005: the north star is client-observed end-to-end latency](../../0005-north-star-is-client-observed-end-to-end-latency.md). Ticket: [#132](https://github.com/pyowell/mokeql/issues/132). Spec: [14 Benchmarking plan](../../../spec/14-benchmarking-plan.md), "Expensive checks run on demand"; the "Added memory" row of [02 North-star metric and latency budget](../../../spec/02-north-star-and-latency-budget.md); PQ6 of [17 Post-quantum security](../../../spec/17-post-quantum-security.md) and [ADR 0022](../../0022-hybrid-post-quantum-by-default.md) decision 3.

This note measures and ranks. It changes no code, profile, crate or workflow on `main`, and it writes no ADR: the ranked table and the budgets are input for a later ADR on size, memory and build-time cuts. The raw numbers are in [`132-size-memory-and-build-cuts.json`](132-size-memory-and-build-cuts.json), one line of JSON.

## How it was measured

**One run.** Every number comes from one boat large sandbox (8 vCPU, 16 GB, Ubuntu 24.04, x86_64), started by

```text
BOAT_TTL=10800 .github/boat/run bash m132-measure.sh
```

on Dec 9, 2026, 02:44 to 03:31 UTC (2,814 s from start to deletion). The commit is `9ce9221` (`main` with spec 17 and ADR 0022). The report says `dirty` only because the measurement script was an untracked file in the worktree. The script is not committed: ADR 0002 sends repository tasks to `xtask`, and this ticket changes no crate on `main`. Each section below gives the command the script ran for its numbers. The run built four release binaries, one after another, each from clean: `ring` (today), `awslc` (aws-lc-rs as rustls's provider, below), `abort` (`CARGO_PROFILE_RELEASE_PANIC=abort`) and `fatlto` (`CARGO_PROFILE_RELEASE_LTO=fat`). Every experimental change (the aws-lc-rs tree, the profile variants and the heap probe crate) existed only on the sandbox. Unless a section says otherwise, its numbers are from commit `9ce9221` on that boat large sandbox.

**Settings for every build.** `RELEASE_VERSION=0.0.0-m132`, so the version string embedded in every binary is the same. `.github/boat/run` sets `CI=true`. The toolchain is Rust 1.94.1 with gcc 13.3.0.

**Tools.** cargo-bloat 0.12.1, cargo-llvm-lines 0.4.48 and cargo-machete 0.8.0 were installed with `cargo install --locked`. cargo-machete 0.10.1, the newest, needs a newer rustc than 1.94.1, so the script fell back to 0.8.0. The heap probes use dhat 0.3.3.

**Sandbox starts.** Two: this measurement run, and the pre-push `.github/boat/run cargo xtask pr`. The pull request's own Checks run is CI's. `boat list` showed no sandbox left after each run.

**Build memory, two figures.** "Largest process" is `/usr/bin/time -v`'s "Maximum resident set size". For cargo, that is the largest single descendant: one `rustc` or the linker. "Machine peak" is the sandbox's highest `MemTotal − MemAvailable`, sampled every 0.5 s during the build, with the idle value before the build beside it. No build was repeated, so there is no true run-to-run figure. The closest control is the `abort` build, which compiles the same crates under another profile: against `ring` it took 11.4 s less wall time and 0.6 GiB less machine peak. Read differences of that size as unresolved.

## Baseline 1: binary size

`cargo build --release --locked -p engine --timings` builds the binary from clean (today's profile: `codegen-units = 1`, Cargo's release defaults otherwise). The stripped size comes from `strip -o` (binutils 2.42) on that binary.

| Build | Unstripped (as built) | Stripped | `.text` |
|---|---|---|---|
| `mokeql`, ring (today) | **34,747,704 B** (33.1 MiB) | **28,930,104 B** (27.6 MiB) | 22,161,008 B |

`strip` alone takes off 5,817,600 B (16.7 %). Cargo's default `strip = "debuginfo"` already drops debug info, so what is left to strip is the symbol table.

**By crate** (`cargo bloat --release -p engine --bin mokeql --crates -n 0`; the top 30, which the JSON holds with the crypto and other rows named in this note). cargo-bloat rebuilt the binary with its symbols kept: its file is 38.3 MiB, and its `.text`, 21.1 MiB, is the same as the measured build's.

| Crate | `.text` | Share | | Crate | `.text` | Share |
|---|---|---|---|---|---|---|
| std (and core/alloc generics) | 6.1 MiB | 29.0 % | | plan | 293.8 KiB | 1.4 % |
| metadata_resolve | 1.5 MiB | 7.1 % | | moka | 288.8 KiB | 1.3 % |
| serde | 1.0 MiB | 4.8 % | | ring | 283.4 KiB | 1.3 % |
| open_dds | 734.1 KiB | 3.4 % | | regex_automata | 257.4 KiB | 1.2 % |
| execute | 668.3 KiB | 3.1 % | | clap_builder | 256.5 KiB | 1.2 % |
| serde_json | 652.1 KiB | 3.0 % | | zstd_sys | 254.9 KiB | 1.2 % |
| h2 | 592.7 KiB | 2.7 % | | graphql_frontend | 254.8 KiB | 1.2 % |
| serde_core | 567.0 KiB | 2.6 % | | indexmap | 225.9 KiB | 1.0 % |
| [Unknown] (C and assembly) | 466.7 KiB | 2.2 % | | hyper | 213.6 KiB | 1.0 % |
| ndc_models | 450.9 KiB | 2.1 % | | pre_ndc_request_plugin | 210.9 KiB | 1.0 % |
| mcp | 382.8 KiB | 1.8 % | | http | 192.3 KiB | 0.9 % |
| axum | 350.5 KiB | 1.6 % | | jsonapi (both crates of that name) | 182.3 KiB | 0.8 % |
| rustls | 350.1 KiB | 1.6 % | | regex_syntax | 180.6 KiB | 0.8 % |
| graphql_schema | 348.3 KiB | 1.6 % | | hyper_util | 170.6 KiB | 0.8 % |
| lang_graphql | 316.2 KiB | 1.5 % | | graphql_ir | 165.9 KiB | 0.8 % |

cargo-bloat attributes a generic function to the crate that defines it, so "std" is mostly core and alloc generics (BTreeMap, Vec, Box, Arc, drop glue) instantiated with the engine's own types. The GraphQL crates (lang_graphql and graphql_*) come to 1,275,597 B of `.text` (5.8 %). Telemetry (every opentelemetry*, tonic*, prost* and tracing* row of the full list) is 383.9 KiB (1.8 %), MCP 382.8 KiB (1.8 %), and JSON:API (jsonapi and oas3) 250.2 KiB (1.2 %).

**By function** (`cargo bloat --release -p engine --bin mokeql -n 40`, in the JSON). No function is above 72.3 KiB. The largest is the GraphQL schema's `build_type_info`. Thirteen of the forty come from metadata-resolve's stages and one from its helpers, and four are moka's `do_run_pending_tasks`, one copy per cache type. By cargo bloat's own count, the other 32,131 functions are 19.6 MiB, 92.7 % of `.text`.

## Baseline 2: monomorphization

`cargo llvm-lines --release <spec>` counts the LLVM IR lines emitted while compiling one crate, including the generics instantiated in it. The top 30 entries of each crate are in the JSON. Below is the total of each crate, and who defines the code in its top 30 (the first path segment of each function's name):

| Crate | IR lines | Copies | Top 30: lines and their defining crates |
|---|---|---|---|
| `-p engine --bin mokeql` | 289,981 | 7,693 | 64,953: alloc (BTreeMap, Box) 32,075, h2 10,231, tokio 8,667, axum 5,001, mokeql 4,080 |
| `-p engine --lib` | 1,458,322 | 35,858 | 360,512: alloc 139,095, serde (`Content` buffering of tagged and untagged enums) 95,782, serde_json 54,940, serde_core 30,449, tracing_util 22,061 |
| `-p open-dds --lib` | 1,330,018 | 19,016 | 426,485: **schemars 227,620** (`SchemaGenerator::subschema_for` alone is 173,460, 13.0 % of the crate), serde_json 58,066 |
| `-p execute --lib` | 1,291,906 | 29,231 | 491,651: serde 208,444, serde_core 92,506, ndc_models 92,250 (`RelationalExpression`'s derived serde) |
| `-p metadata-resolve --lib` | 1,004,913 | 19,500 | 360,574: **alloc 336,462**, nearly all BTreeMap code (93 % of the top 30) |
| `-p graphql-frontend --lib` | 944,019 | 21,379 | 277,289: serde 105,200, serde_json 54,150, serde_core 39,472, alloc 35,482 |
| `-p graphql-schema --lib` | 256,627 | 5,009 | 87,720: alloc 64,281 |
| `-p plan --lib` | 239,639 | 4,512 | 74,330: alloc 57,856 |

Three things stand out:

- **JSON Schema generation is compiled into open-dds for every engine build.** `SchemaGenerator::subschema_for` alone is 13.0 % of open-dds's IR (schemars's rows in its top 30 are 17.1 %), and open-dds is the second-slowest crate to build (54 s). Yet only 667 B of schemars survive in the binary.
- **BTreeMap generics dominate metadata-resolve.**
- **serde's `Content` buffer is the largest single cost in execute and graphql-frontend.** It is what internally tagged and untagged enums deserialize through.

## Baseline 3: heap and RSS on the heavy preset

**Presets.** `cargo xtask supergraphs` writes them, plus `cargo xtask supergraphs --permissions light --models 500 --roles 10` for the light comparison. The files are 2,652,635 B (500 models, 10 roles, heavy), 5,391,635 B (2,000 models, 1 role) and 2,353,385 B (500 models, 10 roles, light). Each preset is served as its last role, as `engine_serves` does it.

**Heap.** A probe crate made on the sandbox only (`crates/utils/m132-heap-probe`, deleted after) calls `engine::resolve_metadata` and then `engine::build_state`, the two calls `engine_serves` makes, so the measurement covers parse, resolve, the GraphQL schema and the rest of the state. It has two binaries:

- `m132-count` counts every allocation around mimalloc, the engine's allocator.
- `m132-dhat` runs dhat 0.3.3 in testing mode.

Both binaries agree to within 0.02 % (0.001 % on the heavy preset). dhat took 180 s on the heavy 500-model preset, against 3.5 s for the counter, because dhat records a backtrace per allocation.

| Preset | Peak heap (dhat `max_bytes`) | Peak during resolve | Live after resolve | Live after state | Allocations (dhat `total_blocks`) | Bytes allocated (`total_bytes`) |
|---|---|---|---|---|---|---|
| **500 models × 10 roles, heavy** | **138,541,889 B** (132.1 MiB) | 65.0 MB | 46.7 MB | 137.0 MB | **58,962,846** | 8.71 GB |
| **2,000 models × 1 role** | **158,101,951 B** (150.8 MiB) | 97.0 MB | 72.1 MB | 154.3 MB | 2,145,912 | 0.52 GB |
| 500 models × 10 roles, light (counter) | 92,206,481 B | 42.9 MB | 30.3 MB | 90.7 MB | 2,121,099 | 0.47 GB |

The peak sits at the end, in the state. On every preset, `build_state` holds more than the resolved metadata: 90 MB on top of 47 MB for the heavy 500-model graph, 82 MB on top of 72 MB for the 2,000-model graph with one role.

**The heavy shape makes 28 times the allocations of the light one** (59 M against 2.1 M, 8.7 GB against 0.47 GB allocated) for a file only 13 % bigger. Its peak is only 1.5 times higher. That fits #8's hypothesis, which was not profiled: resolving every relationship predicate clones the object types.

**RSS of the real binary.** The release `mokeql` was started as `--metadata-path <preset> --authn-config-path <noAuth as the last role> --port 3901`. It ran against the release custom connector (`ENABLE_RELATIONSHIP_SUPPORT=1`, port 8102). It served `engine_serves`'s query on the first and last actor models, with HTTP 200, no errors and the expected row counts. After a 2 s pause, `VmRSS` and `VmHWM` were read from `/proc/<pid>/status`. One run each:

| Preset | Ready (start to `/health`) | RSS before query | **RSS after warm-up query** | Peak (`VmHWM`) |
|---|---|---|---|---|
| **500 models × 10 roles, heavy** | 3,230 ms | 209,872 KB | **215,404 KB** (210.4 MiB) | 215,404 KB |
| **2,000 models × 1 role** | 579 ms | 242,132 KB | **252,036 KB** (246.1 MiB) | 252,036 KB |
| 500 models × 10 roles, light | 1,023 ms | 143,572 KB | 150,088 KB (146.6 MiB) | 157,884 KB |

**What the RSS numbers say:**

- **About 84 MB of RSS is not live heap.** For the heavy 500-model graph, RSS (220.6 MB) minus live heap (137.0 MB) leaves about 84 MB: mapped code, the allocator's retained pages, thread stacks and the runtime.
- **The tier 1 caches are empty at this point.** Their bounds (ADR 0015: 16 + 32 + 32 MiB) can add up to 80 MiB under traffic.
- **Spec 02's "Added memory" row is not answered here.** It compares against the stock engine, and building stock needs the upstream commit's history, which a sandbox started by `.github/boat/run` does not have.

**A lead, not investigated.** On this sandbox, parse and resolve of the heavy 500-model preset took 3.3 s: the probe's `resolve_ms` was 3,341 and the binary was ready in 3,230 ms. #62's note measured 1.76 s on Dec 6, on another sandbox. That is worth a look in its own ticket, with both commits built on one sandbox.

## Baseline 4: build cost

| Command (cold: empty `target/`, registry fetched) | Wall | CPU (user + sys) | Largest process | Machine peak (idle before) |
|---|---|---|---|---|
| `cargo build --release --locked -p engine --timings` | **125.6 s** | 610 s | **1.20 GiB** | **5.27 GiB** (1.32 GiB) |
| `cargo xtask pr` | **234.1 s** | 1,271 s | **1.83 GiB** | **3.55 GiB** (1.01 GiB) |

`cargo xtask pr`'s own steps took: patches and brand check, seconds; fmt, 1 s; check, 63 s; clippy, 19 s; nextest with its build, 144 s (826 passed, 15 skipped); doctests, 5 s. It left an 11.8 GB `target/`.

The slowest units of the release build (`--timings`; the 30 slowest are in the JSON):

| Unit | Seconds | Unit | Seconds |
|---|---|---|---|
| engine (lib) | 58.1 | ndc-models 0.2.12 | 14.3 |
| open-dds | 54.0 | oas3 | 12.2 |
| metadata-resolve | 39.9 | graphql-schema | 10.8 |
| execute | 38.0 | rustls | 9.8 |
| graphql-frontend | 34.8 | opentelemetry_sdk | 9.5 |
| zstd-sys (build script, C) | 19.7 | reqwest | 9.1 |
| mcp | 15.9 | `mokeql` (bin) | 8.3 |

With `codegen-units = 1`, each workspace crate compiles in one LLVM unit, so the engine's own crates are most of the critical path. The 449 units sum to 625 s of compile time.

## Baseline 5: workspace weight

| Question | Answer | Command |
|---|---|---|
| Is the SQL / DataFusion path in `mokeql`? | **No.** DataFusion is in the workspace only through `crates/custom-connector`, the test and benchmark connector; no `sql` crate is left. | `cargo tree -p engine -e normal -i datafusion` (nothing to print) |
| What does DataFusion cost? | It costs nothing in the binary. On the build side, the custom connector's release build took 169 s on top of an engine already built in the same `target/` (Arrow and DataFusion, which the engine does not share). `cargo xtask pr` builds it too, for the tests; its share there was not separated. | `cargo build --release --locked --bin custom-connector` |
| Is the JSON:API frontend in `mokeql`? | **Yes.** `crates/jsonapi` (3.0.0) and the `jsonapi_library` git crate (0.7.0) come in through `engine`, plus `oas3` for the OpenAPI document. The mcp crate does not depend on them. | `cargo tree -p engine -e normal -i jsonapi@3.0.0`, `-i jsonapi@0.7.0` |
| What does JSON:API cost? | 250 KiB of `.text` (jsonapi 182.3 KiB for both crates, oas3 67.9 KiB), and 22.7 s of unit time (oas3 12.2, jsonapi 7.5, jsonapi_library 3.0) out of 625 s | `cargo bloat --crates`, `--timings` |
| Unused dependencies | One: `itertools` in `crates/custom-connector` | `cargo machete` |
| Duplicated crates in `mokeql`'s graph | bitflags 1/2 (concolor), foldhash 0.1/0.2, getrandom 0.2/0.3/0.4 (ring, rand_core), hashbrown 0.12/0.17 and indexmap 1/2 (schemars 0.8, serde_with), rand, rand_chacha and rand_core 0.8/0.9 (jsonwebkey, tungstenite; opentelemetry_sdk), thiserror 1/2 (graphql-parser, jsonwebkey, tungstenite), ndc-models 0.1.7/0.2.12 (on purpose: NDC v0.1 connectors), convert_case (proc macros only). 337 packages on normal edges, 351 with build dependencies. | `cargo tree -p engine -e normal -d --depth 1`; the workspace list is in the JSON |
| Allocator | **mimalloc 0.1.52 confirmed**: the `#[global_allocator]` of `crates/engine/bin/engine/main.rs`, 52.6 KiB of `.text` | `cargo tree -p engine -e normal -i mimalloc` |

## aws-lc-rs against ring (input for ADR 0022's PQ6)

**What was built.** The same tree, copied to a path of the same length, with exactly three changes:

1. `Cargo.toml`: reqwest's `rustls-tls` feature becomes `rustls-tls-webpki-roots-no-provider`. That is `rustls-tls` without `__rustls-ring`, with the same webpki roots.
2. `crates/engine/Cargo.toml`: adds `rustls = { version = "0.23", default-features = false, features = ["aws_lc_rs"] }`.
3. `crates/engine/bin/engine/main.rs`: the first line of `main` is `let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();`. reqwest 0.12 without a ring provider panics with "No provider set" unless a process default is installed.

Then `cargo fetch` and `cargo build --release --locked -p engine --timings`, from clean.

**The lockfile.** `cargo fetch` added aws-lc-rs 1.19.0, aws-lc-sys 0.47.0, cmake 0.1.58, dunce 1.0.5 and fs_extra 1.3.0. It dropped quinn, quinn-proto, quinn-udp, lru-slab, cfg_aliases, rand_pcg and rustc-hash, none of which is in `mokeql`'s graph.

**The result.** rustls and rustls-webpki run on aws-lc-rs. ring stays in the binary for `jsonwebtoken` 9.3.1 (JWT verification) alone: 84 `ring_core` symbols remain, against 115 before, and 1,645 aws-lc symbols are new. Both binaries started and served the chinook workload with 0 errors, so the provider installs. No TLS connection was made: the workload's connector is plain HTTP.

**FIPS.** It is the FIPS-off default build. `aws-lc-fips-sys` is in neither the lockfile nor the graph. rustls's `aws_lc_rs` feature turns on `aws-lc-rs/aws-lc-sys` and `aws-lc-rs/prebuilt-nasm` only.

**C toolchain.** The sandbox image already had gcc 13.3.0, clang and CMake 3.31.3 (no nasm, which x86_64 Linux does not need). The run installed nothing. The `cmake` crate is a build dependency of aws-lc-sys and was compiled. Whether aws-lc-sys's build script called CMake or used its cc builder was not recorded, so a build host without CMake is untested.

| | ring (today) | aws-lc-rs | Delta |
|---|---|---|---|
| **Unstripped** | 34,747,704 B | 37,481,680 B | **+2,733,976 B (+7.87 %)** |
| **Stripped** | 28,930,104 B | 31,504,192 B | **+2,574,088 B (+8.90 %)** |
| `.text` | 22,161,008 B | 23,962,416 B | +1,801,408 B (+8.13 %) |
| `.rodata` | 1,499,480 B | 2,025,688 B | +526,208 B |
| cargo bloat, crypto rows | rustls 350.1 KiB, ring 283.4 KiB, [Unknown] 466.7 KiB | aws_lc_sys 1.3 MiB, [Unknown] 946.6 KiB, rustls 364.7 KiB, ring 176.5 KiB, aws_lc_rs 22.6 KiB | |
| Clean build, wall | 125.6 s | 114.9 s | −10.7 s, **not attributable**: the `abort` build of the same crates took 114.2 s, and `ring`, the first release build of the run, used 88 s more CPU though it compiles less |
| Clean build, CPU (user + sys) | 610 s | 522 s | not attributable (above) |
| Largest process | 1.20 GiB | 1.08 GiB | no increase seen |
| Machine peak above idle | 3.95 GiB | 2.88 GiB | no increase seen (unresolved below about 0.6 GiB) |
| aws-lc-sys build script (`--timings`) | | 34.5 s, one unit, run alongside other crates | |
| aws-lc-rs | | 1.2 s | |
| ring's own units | 10.1 s (build script run 7.3 s, lib 2.4 s) | 8.3 s (still built, for JWT) | |
| RSS after warm-up, 500 × 10 heavy | 215,404 KB | 222,944 KB | +7,540 KB (+3.5 %), one run |
| RSS after warm-up, 2,000 × 1 | 252,036 KB | 254,136 KB | +2,100 KB (+0.8 %), one run |
| RSS after warm-up, 500 × 10 light | 150,088 KB | 159,820 KB | +9,732 KB (+6.5 %), one run |

**Latency.** Outbound TLS to the connector is not on the request path (the connector is plain HTTP here, and TLS runs once per connection in any case). So the expectation was flat, and it was flat where the harness is steady.

Chinook, `cargo xtask bench crates/latency-harness/workloads/chinook.json --repeat 2 -- --variant ring=… --variant awslc=… --variant abort=… --variant fatlto=…`. All four builds ran in the same harness run, alternating; 2 runs each, each with 5 s of warm-up and 20 s measured; median of the 2 runs, in µs. The run took 13 min 52 s, with 0 errors:

| Profile | ring p50 / p99 | aws-lc-rs p50 / p99 | aws-lc-rs ÷ ring |
|---|---|---|---|
| one core, c1 | 603.5 / 1,402.8 | 592.2 / 1,395.7 | 98.1 % / 99.5 % |
| one core, c8 | 1,039.6 / 2,342.1 | 1,018.1 / 2,230.7 | 97.9 % / 95.2 % |
| all cores, c1 | 750.8 / 1,618.6 | 730.7 / 1,849.8 | 97.3 % / 114.3 % |
| all cores, c8 | 1,239.8 / 2,684.8 | 2,233.6 / 5,641.6 | 180 % / 210 % (noise, below) |

On all cores at c8, one of the two aws-lc-rs runs measured p50 1,305.8 µs and the other 3,161.3 µs. The `abort` build shows the same split in the same profile (1,331.6 and 3,353.9 µs). That is the all-cores instability #5 already reported (one run spread 22 %), not the provider. Two runs cannot tell a few percent apart.

**The delta for PQ6:** with aws-lc-rs as rustls's provider and ring kept for JWT, the stripped `mokeql` grows by **2,574,088 B (+8.90 %)**, from 28,930,104 to 31,504,192 B. Unstripped, it grows by 2,733,976 B (+7.87 %). Clean build time and peak build memory showed no increase, but with no repeated build a difference under about 11 s or 0.6 GiB is not resolved here. One unit, aws-lc-sys's build script, takes 34.5 s, alongside other crates. RSS after warm-up is 2 to 10 MB higher, from one run each.

When `jsonwebtoken` moves off ring (ADR 0022 phase 3), ring's remaining 176.5 KiB of `.text` and its build units should go too. That is an estimate from cargo bloat's crate rows, not a build. This note does not propose or decide the PQ6 ceiling.

## Ranked cuts

The candidates, in the order this note would take them. Speed comes first, so nothing that costs end-to-end latency ranks high. Then the measured size, memory or build saving per unit of risk and effort.

- **Latency** is the chinook bench above (paired, 2 runs, as a percentage of `ring` on the one-core profiles, p50 / p99) where it was measured, otherwise "estimated".
- **Upstream file** means the cut edits a file from the upstream split, which then needs the MokeQL notice (ADR 0012).
- Sizes are bytes of the `mokeql` binary, or of `.text` where cargo bloat is the source.

| Rank | Cut | Binary size | Peak RSS | Build time (memory) | Latency p50 / p99 | Risk | Effort | Upstream file |
|---|---|---|---|---|---|---|---|---|
| 1 | Strip symbols from the shipped binary (`strip = "symbols"` in release, or at packaging), keeping an unstripped copy for perf and cargo bloat | **−5,817,600 B (−16.7 %)**, measured with `strip` | none (estimated: the symbol table is not loaded) | none (estimated) | none: same code (estimated) | low: panic backtraces lose function names unless symbolized from the kept copy | S | yes, root `Cargo.toml` (or `Dockerfile`) |
| 2 | Stop cloning the object types per relationship predicate in metadata resolve (#8's hypothesis), after a profile | ~0 (estimated) | small (estimated): heavy resolve peaks at 65 MB of the 138.5 MB total | none | request path none; startup: heavy resolve 3.3 s here against 0.6 s for the light shape, estimated to move toward it | medium: permission semantics; the resolve snapshots guard it | M | yes, metadata-resolve |
| 3 | Compile open-dds's JSON Schema derives (schemars) only for the schema generator, behind a feature | ~0 (measured: 667 B of schemars are left in the binary) | none | `subschema_for` alone is 13.0 % of open-dds's IR (schemars 17.1 % of its top 30), and open-dds is the second-slowest unit (54 s); estimated −5 to −10 s of the 126 s clean build | none (estimated: compile-time code; 667 B reach the binary) | low to medium: `metadata-schema-generator` and the JSON Schema fixtures must turn the feature on | M | yes, open-dds |
| 4 | A boat snapshot with a warm `target/` for CI (`.github/boat/README.md`, "A snapshot later") | none | none | estimated 1 to 2 min off the 234 s cold `cargo xtask pr`, most of which is compiling (check 63 s, nextest 144 s); a snapshot must be remade when the toolchain or `Cargo.lock` changes | none (estimated: CI only) | low | M | no |
| 5 | The mold linker in CI | none (the release build is not changed) | none | estimated 10 to 30 s of `cargo xtask pr`, which links dozens of test binaries; not measured | none (estimated: CI only) | low | S | yes if in `.cargo/config.toml`; no if `xtask` sets it |
| 6 | Remove `itertools` from `crates/custom-connector` (`cargo machete`) | 0 (not in `mokeql`) | none | ~0 | none (estimated: not in `mokeql`) | none | S | yes |
| 7 | Remove the JSON:API frontend, **only if Paul says it is not served** (product question, below) | **−250 KiB `.text` (1.2 %)** | estimated: the JSON:API catalog in `build_state` (not separated from the 60 to 90 MB of state) | 22.7 s of unit time; estimated −5 s wall | none on `/graphql` (estimated: another route) | product decision; ADR 0006 routes MCP "on the JSON:API path through `plan_query_request`" (not through the jsonapi crate, which mcp does not depend on) | M | yes, engine routes and state |
| 8 | Dedupe duplicated crates (rand 0.8, thiserror 1, indexmap 1 and hashbrown 0.12, getrandom ×3, bitflags 1, foldhash 0.1); ndc-models 0.1 stays | estimated under 100 KiB | ~0 | a few seconds of unit time (estimated) | none (estimated) | medium: needs newer tungstenite (graphql-ws), the jsonwebkey fork, schemars 1, graphql-parser | M to L | yes |
| 9 | `default-features = false` and fewer features on heavy dependencies. reqwest's defaults are already off; first, drop its `zstd` feature and keep gzip; then clap's defaults (clap_builder is 256.5 KiB) and regex's Unicode tables (regex_automata and regex_syntax are 438 KiB), estimated tens of KiB each | **−255 KiB `.text`** (zstd_sys) | ~0 | zstd-sys's build script is 19.7 s, the sixth-slowest unit; estimated 0 to −20 s wall | estimated neutral; connectors that answer with zstd would answer with gzip | low to medium: the workspace's comment prefers zstd | S | yes, root `Cargo.toml` |
| 10 | PGO (estimate only) | about the same (estimated) | none | two builds plus a training run on chinook: estimated +4 to 6 min per release | estimated: engine overhead is 28 to 40 % of end to end at p50 (#9); a 5 to 15 % engine CPU gain would be about 2 to 5 % end to end | medium: the profile must track the code and the workload | L | no (release tooling in `xtask`) |
| 11 | Fewer `BTreeMap`s in metadata-resolve's internal maps (IndexMap or HashMap where order is not output) | estimated part of the 6.1 MiB "std" `.text` share | estimated lower live heap | metadata-resolve's 40 s unit; BTreeMap is 93 % of its top-30 IR | estimated slight gain in IR and plan lookups | medium to high: iteration order shows in snapshots and schema order | L | yes |
| 12 | Interned metadata names | estimated small | estimated: a share of the 137 to 154 MB live after state; the name bytes were not measured | none | estimated slight gain in comparisons | medium | L | yes, open-dds and metadata-resolve |
| 13 | Lazy per-role schemas | none | estimated small: the 2,000-model graph holds 82 MB of state with **one** role, so most of the state is not per role | none | the first request of each role pays the build (p99 risk) | medium | L | yes |
| 14 | bumpalo arenas for resolve-time temporaries | none | estimated none: the peak is the state | none | startup only: heavy resolve allocates 8.7 GB in 59 M blocks to peak at 138.5 MB | medium | L | yes; after rank 2 |
| 15 | Feature-gate telemetry exporters (OTLP, tonic, prost, zipkin, stdout) | up to −383.9 KiB `.text` (1.8 %) | ~0 | about 21 s of unit time; estimated −5 s wall | none (estimated: exporters run off the request path) | medium: spec 13's traces and `Server-Timing` rely on `tracing-util`; only the exporters could go | M | yes, tracing-util |
| 16 | `panic = "abort"` | **−7,565,928 B (−21.8 %)** unstripped, −5,247,736 B (−18.1 %) stripped; `.gcc_except_table` goes and `.text` shrinks by 3.0 MB | none measured | 114.2 s against 125.6 s (not attributable, see "Build memory"); build memory about the same | one core: c1 97.5 % / 95.0 %, c8 106.4 % / 112.4 %; not distinguishable with 2 runs | **high**: a panic in any request handler would abort the whole process, where tokio isolates it to one task today; the engine has no `catch_unwind` of its own | S to flip, L for a no-panic audit | yes, root `Cargo.toml` |
| 17 | `debug = 0` for dev and test in CI (CI already uses `line-tables-only`, set by `xtask` under `CI`) | none | none | estimated small | none (estimated: CI only) | low: no line numbers in test backtraces | S | no (`xtask`) |
| 18 | sccache | none | none | estimated none on throwaway sandboxes without a remote cache; a remote cache is a service outside boat that needs a secret (SECURITY-BOAT) | none (estimated: CI only) | medium | M | no |
| 19 | BOLT (estimate only) | about the same | none | a perf or instrumented step after PGO | estimated a few percent more on top of PGO | medium | L | no |
| 20 | DataFusion out of the workspace's builds (an optional relational feature of the custom connector) | 0 (not in `mokeql`) | none | most of the connector's 169 s release build, in every `cargo xtask bench`, and an unmeasured share of `cargo xtask pr` | none (estimated: not in `mokeql`) | high: the relational query tests need it | L | yes, custom-connector |
| 21 | Fat LTO (**not recommended**: build time doubles for no latency gain) | −3,605,552 B (−10.4 %) unstripped, −1,685,808 B (−5.8 %) stripped; `.text` unchanged (−13,680 B), the saving is symbols, relocations and unwind tables | none (estimated) | **239.3 s against 125.6 s (+91 %)**; largest process **2.59 GiB** against 1.20 GiB | one core: c1 101.0 % / 115.4 %, c8 103.5 % / 106.9 %: no gain | low | S | yes, root `Cargo.toml` |
| 22 | Feature-gate MCP or GraphQL (**not recommended**: they are the product) | MCP −382.8 KiB, GraphQL crates −1,275,597 B of `.text` | — | — | — | — | — | — |
| cost | **aws-lc-rs as rustls's provider** (ADR 0022 decision 3, approved) | **+2,733,976 B (+7.87 %)** unstripped, **+2,574,088 B (+8.90 %)** stripped | +2.1 to +9.7 MB after warm-up (one run each) | aws-lc-sys build script 34.5 s (one unit, run alongside other crates); no increase seen in clean wall time or build memory (unresolved below about 11 s and 0.6 GiB) | one core: c1 98.1 % / 99.5 %, c8 97.9 % / 95.2 %: flat | low: a C library (needs a C compiler; CMake was on the image) | S | yes, root `Cargo.toml`, `crates/engine/Cargo.toml`, `main.rs` |
| keep | mimalloc | — | — | — | — | confirmed in use; no number here argues for another allocator | — | — |
| as is | Tier 1 caches bounded by bytes (ADR 0015) | — | empty after warm-up; up to 80 MiB more under traffic | — | — | measured as they stand; nothing recommended (#86) | — | — |
| done | `opt-level = 3`, `codegen-units = 1` | — | — | — | — | already in effect: the release default and the workspace profile | — | — |

## Proposed budgets (proposals for the later ADR, not decisions)

| Budget | Proposal | Today (this run) | Measured by |
|---|---|---|---|
| **Binary size**: stripped `mokeql`, release, Linux x86_64 | **≤ 32 MiB (33,554,432 B)**; report any change over 1 % in the on-demand run | 28,930,104 B (27.6 MiB) with ring; 31,504,192 B (30.0 MiB) with aws-lc-rs | `strip -o` on `cargo build --release --locked -p engine` |
| **Peak RSS on the heavy preset**: after `engine_serves`'s warm-up query, tier 1 caches empty | **500 models × 10 roles, heavy: ≤ 240 MiB; 2,000 models × 1 role: ≤ 272 MiB** | 210.4 and 246.1 MiB with ring; 217.7 and 248.2 MiB with aws-lc-rs | `VmHWM` and `VmRSS` of the release binary, as in baseline 3 |
| **Peak build memory**: a clean release build of `-p engine`, and a cold `cargo xtask pr`, on a large sandbox | **machine peak ≤ 8 GiB, and no single compiler or linker process above 3 GiB** | release: 5.27 GiB machine peak, 1.20 GiB largest process (2.59 GiB with fat LTO); `cargo xtask pr`: 3.55 GiB and 1.83 GiB | `/usr/bin/time -v` and the 0.5 s `MemAvailable` sampler of this note |

The size budget leaves about 2 MiB for growth after the approved aws-lc-rs change. It is not ADR 0022's PQ6 ceiling, which that ADR sets from the delta above. If PQ6 is set lower, PQ6 wins. The RSS budgets leave about 10 to 14 % headroom over today and sit beside spec 02's relative "≤ 50 MB over the stock engine", which still needs the stock engine measured on the same presets. The memory budget keeps a release build and the pre-push command within half of a large sandbox.

## Questions for Paul

- **Is the JSON:API frontend served in v1?** Removing it saves 250 KiB of `.text` and 22.7 s of unit time (rank 7). Whether a frontend ships is a product decision, so this note does not rank it higher or lower than measured.

## Deviations

- **cargo llvm-lines ran per crate**: on the engine binary as asked, and also on the engine library and six other workspace crates. The binary's own crate holds little code, so its top 30 alone would not show where the generics are.
- **Peak heap and RSS cover the heavy 500-model preset and the 2,000-model one-role preset**, plus the light 500-model preset for comparison. The other presets were not run.
- **One run each** for RSS, and two harness runs per build for latency. They are enough to show no large effect, not to resolve a few percent.
