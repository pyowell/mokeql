# As built: the December 2026 cargo-audit triage

Under [ADR 0002: Rust only](../../0002-rust-only.md), which names cargo-audit as the advisory tool. Ticket [#127](https://github.com/pyowell/mokeql/issues/127): the nightly audit of `Cargo.lock` (`nightly.yml`) reported 24 vulnerabilities and 21 warnings.

## What changed

- `Cargo.lock` only, no `Cargo.toml` edit: each vulnerable crate moved to a semver-compatible patched release with `cargo update -p <crate>` (`--precise` where the newest release went further than the fix needs).
- `.cargo/audit.toml` ignores one more advisory, RUSTSEC-2026-0387, with its own reason, and carries the upstream-file notice ([ADR 0012](../../0012-patch-list-generated-from-notices-in-files.md)).

Two bumps were held below the newest release on purpose, because the engine runs them on the request path:

- **zstd**: tower-http compresses responses and reqwest decompresses connector responses with it. `zstd-sys` 2.2.0 bundles libzstd 1.6.0; 2.1.3 has the fix and keeps libzstd 1.5.7, so the compressor the engine runs is unchanged. `zstd` 0.13.5 and `zstd-safe` 7.4.1 are the newest releases that accept it.
- **tokio**: 1.53.3, the first fixed release of a newer line (the advisory has none for 1.52), not 1.54.

## The advisories

Vulnerabilities (the 24 that failed the nightly):

| Advisory | Crate | Resolution |
| --- | --- | --- |
| RUSTSEC-2026-0594 | cookie 0.18.1 | bumped to 0.18.3 |
| RUSTSEC-2026-0387 | crypto-bigint 0.5.5 | ignored: compiled only for the JWT crate's tests (dev-dependency jsonwebkey, git-pinned, needs p256 0.13); the fix is a breaking 0.7 that elliptic-curve 0.13 cannot take |
| RUSTSEC-2026-0338, -0339, -0340, -0341, -0342, -0523, -0524 | quinn-proto 0.11.16 | bumped to 0.11.19 (lockfile only: reqwest's HTTP/3 is off) |
| RUSTSEC-2026-0538 | quinn-udp 0.5.14 | bumped to 0.5.16 (lockfile only) |
| RUSTSEC-2026-0285, -0346, -0348, -0349 | rustls 0.23.40 | bumped to 0.23.48 |
| RUSTSEC-2026-0382 | rustls-webpki 0.103.13 | bumped to 0.103.17 |
| RUSTSEC-2026-0649, -0650 | serde_json 1.0.150 | bumped to 1.0.157 |
| RUSTSEC-2026-0435 | thrift 0.17.0 | bumped to 0.23.0, by parquet 57.3.3 (custom connector only) |
| RUSTSEC-2026-0592 | url 2.5.8 | bumped to 2.5.9 |
| RUSTSEC-2026-0381 | webpki-roots 1.0.7 | bumped to 1.0.12 |
| RUSTSEC-2026-0391 | zstd 0.13.3 | bumped to 0.13.5 |
| RUSTSEC-2026-0398, -0403 | zstd-safe 7.2.4 | bumped to 7.4.1 |
| RUSTSEC-2026-0410 | zstd-sys 2.0.16 | bumped to 2.1.3 (libzstd 1.5.7 still) |

Warnings (reported, never failing the run):

| Advisory | Crate | Resolution |
| --- | --- | --- |
| RUSTSEC-2026-0442 | arrow-data 57.3.1, unsound | bumped to 57.3.3 with the other arrow crates |
| RUSTSEC-2026-0595 | parquet 57.3.1, unsound | bumped to 57.3.3 |
| RUSTSEC-2026-0486 | rustix 1.1.4, unsound | bumped to 1.1.6 |
| RUSTSEC-2026-0386 | tokio 1.52.3, unsound | bumped to 1.53.3 |
| RUSTSEC-2026-0395, -0396, -0397, -0399, -0400, -0401, -0402, -0404, -0405, -0406 | zstd-safe 7.2.4, unsound | bumped to 7.4.1 |
| RUSTSEC-2025-0141 | bincode 1.3.3, unmaintained | left reported: no maintained release to move to |
| RUSTSEC-2026-0543 | chrono 0.4.45, unmaintained | left reported: no replacement without changing the engine |
| RUSTSEC-2026-0555 | chrono-tz 0.10.4, unmaintained | left reported, as chrono |
| RUSTSEC-2026-0542 | humantime 2.3.0, unmaintained | left reported: no maintained release |
| RUSTSEC-2026-0173 | proc-macro-error2 2.0.1, unmaintained | left reported: a build-time proc macro, no maintained release |

| (no advisory) | chacha20 0.10.0, yanked | left reported: reached only by the custom connector's `rand` 0.10 |
| (no advisory) | pin-project-lite 0.2.17, yanked | left reported: not an advisory, and outside this ticket's bumps |

After the bumps, `cargo-audit audit` on the whole lockfile finds no vulnerability and 7 warnings (the five unmaintained crates and the two yanked ones).

The unmaintained warnings stay visible rather than ignored: ignoring them would hide the day a maintained release appears, and they do not fail the nightly.

**Decision (technical, an agent's, Paul can overrule):** the held-back zstd and tokio versions above.
