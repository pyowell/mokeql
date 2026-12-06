# As built: the instruction-count gate on pull requests

Under [ADR 0005: the north star is client-observed end-to-end latency](../../0005-north-star-is-client-observed-end-to-end-latency.md). Ticket [#11](https://github.com/pyowell/mokeql/issues/11), pull request [#47](https://github.com/pyowell/mokeql/pull/47). Spec: [14 Benchmarking plan](../../../spec/14-benchmarking-plan.md), "Gate CI". (ADR 0005 and the spec arrive with [#45](https://github.com/pyowell/mokeql/pull/45); until it merges, these two links do not resolve, and ADR 0005's "Notes as built" index gets this note's line then.)

## What runs

Every pull request whose diff touches `crates/`, `xtask/`, `.cargo/`, the Cargo files, `rust-toolchain.toml`, `.github/boat/setup` or `checks.yml` runs `cargo xtask bench-gate <base> <head>` in its Checks job on a boat runner, after `cargo xtask pr`:

1. `git merge-base` of the pull request's base and head.
2. A detached git worktree of each, `target/bench-gate/base` and `target/bench-gate/head`, each built in a target directory of its own.
3. Every `iai_*` bench target on the merge base, saved as the iai-callgrind baseline `merge_base`; then on the head with `--baseline=merge_base --callgrind-limits=ir=3%`.
4. The gate fails when a benchmark's instruction count (callgrind's `Ir`) grows by more than 3%. iai-callgrind exits with 3 on a regression and cargo passes that code on (only without `--no-fail-fast`), so a regression and a crashed benchmark are reported apart.

**Decision (technical, an agent's, Paul can overrule):** the spec says "Every PR"; the gate runs on every pull request whose diff could move an instruction count, and is skipped for the rest (docs only, say), which would pass anyway. This follows "PR checks judge the diff" and saves about four minutes of a boat runner per docs-only pull request. Dropping the `if:` from the step in `checks.yml` makes it run on every pull request.

It judges the diff only: both sides are measured in the same job on the same machine; no numbers are stored between runs. It needs the git history, so it runs in CI, not through `.github/boat/run`. The pre-push command stays `cargo xtask pr`.

Tools: iai-callgrind `=0.16.1` (pinned to the runner binary), valgrind from Ubuntu, the prebuilt `iai-callgrind-runner` 0.16.1 checked against its SHA-256 (`.github/boat/setup --bench`).

## The benches

| Target | Benchmarks | Instructions (merge base of the test runs) |
| --- | --- | --- |
| `crates/engine/benches/iai_execute.rs` | parse, normalize, generate IR, generate query plan, for the six queries of `execute.rs` (24) | parse 7,168 to 70,979; normalize 19,179 to 140,550; IR 7,095 to 40,255; plan 19,886 to 169,214 |
| `crates/metadata-resolve/benches/iai_metadata_resolve.rs` | `metadata_resolve::resolve` on six test cases of `metadata_resolve.rs` (6) | 139,069 to 1,939,998 |

Both use mimalloc, the engine's allocator. Each benchmark runs once, in its own process under valgrind; its setup (resolving metadata, building the schema, the stages before the one measured) is not counted. Left out: executing the query plan (it calls a connector over HTTP) and the `simple` metadata case (below). A new hot path joins the gate with a bench target named `iai_<name>`.

## The two runs that check it

Both test pull requests are based on `impl/issue-11` (which has the benches) and add a loop to `lang_graphql::parser::Parser::parse_executable_document`:

| Run | Change | Result |
| --- | --- | --- |
| [#50, run 47684227263](https://github.com/pyowell/mokeql/actions/runs/47684227263) | 150 iterations, about 600 instructions | **Failed**: 5 of the 6 parse benchmarks over 3% (+6.35% to +8.47%); the long query `select_many_where` +0.86%, under the limit. |
| [#51, run 47684232419](https://github.com/pyowell/mokeql/actions/runs/47684232419) | 10 iterations, about 14 instructions | **Passed**: parse +0.02% to +0.20%; the largest move elsewhere +1.03% (generate IR, object relationship); metadata resolve within 0.03%. |

Time on a `boat-large` runner: the gate step about 3m50s (two release builds of about 1m30s each, then about 20 s of benchmarks per side), the whole Checks job about 6m40s.

## What the first runs taught

- **One target directory for both sides measured nothing.** Cargo hashes the workspace's own packages by their path relative to the workspace root, so the head's checkout looked like the merge base's, its build finished in 0.15 s, and the head ran the merge base's binaries ("No change" everywhere). Each side now has its own target directory.
- **Paths of different lengths moved counts in code nobody changed.** With sides named `merge-base` and `head`, metadata resolve of empty metadata went 18,600 to 20,880 instructions (+12%) on a change to the parser, which metadata-resolve does not link. The same binary run twice gives the same counts (within 0.04%); the same source built at another path does not, because valgrind fixes every address and the paths end up in the binaries. A one-sandbox experiment reproduced it: with mimalloc, `boolean_expression_basic` went 144,430 to 147,217 between the two paths; with the system allocator it stayed within 0.03%. The sides are now `base` and `head`, of the same length, and a unit test keeps them so.
- **The `simple` case left the gate.** Resolving empty metadata is about 18,000 instructions of fixed overhead, and layout alone can move it by more than 3%.
- **iai-callgrind baseline names** take only ASCII letters, digits and `_`.

## Limits

- A change that alters what a benchmark binary contains still shifts its layout: on #51 that moved unrelated pipeline benchmarks by up to 1.03%. A benchmark of a few thousand instructions can therefore fail on layout alone. If a benchmark the pull request cannot reach regresses, treat it as a flaky gate (open a `flaky:` issue), not as a product regression.
- The gate stops at the first bench target that regresses, so targets after it are not shown in that run.
- `metadata_resolve.rs`'s criterion cases for large real-world metadata read files this repository does not have, so they have no iai twin.
