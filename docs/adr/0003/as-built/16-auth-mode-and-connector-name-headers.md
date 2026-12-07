# As built: `X-MokeQL-Auth-Mode` and `x-mokeql-connector-name`, through `mokeql-brand`

Under [ADR 0003: MokeQL names are `x-mokeql-*` only](../../0003-x-mokeql-headers-only.md). Ticket [#16](https://github.com/pyowell/mokeql/issues/16). Spec: [08 Rebranding](../../../spec/08-rebranding.md), "Phase A". Also follows [ADR 0004](../../0004-rebrand-in-two-phases-keeping-apache-attribution.md) (phase A renames go through `crates/mokeql-brand`) and [ADR 0012](../../0012-patch-list-generated-from-notices-in-files.md) (notices and the patch list).

Below, "the old name" means upstream's spelling of a renamed name, given once in the first table.

## What changed

| Old | New | Where |
| --- | --- | --- |
| `X-Hasura-Auth-Mode`, the default of `--auth-mode-header` (`AUTH_MODE_HEADER`) | `X-MokeQL-Auth-Mode` | `crates/engine/bin/engine/main.rs`: the clap `default_value` is now `mokeql_brand::AUTH_MODE_HEADER`, and the option's doc comment (shown by `--help`) names the new default. |
| `x-hasura-connector-name`, added to every request the engine sends a data connector | `x-mokeql-connector-name` | `crates/execute/src/ndc.rs`: the file's own `CONNECTOR_NAME_HEADER` const is replaced by `use mokeql_brand::CONNECTOR_NAME_HEADER`; `append_request_context_headers` is unchanged. The value is still `<subgraph>:<connector>`. |

`crates/mokeql-brand` gains `AUTH_MODE_HEADER` and `CONNECTOR_NAME_HEADER`. The auth mode header keeps the mixed-case spelling the spec gives, as `--help` shows it; header lookups ignore case. The connector name header is lower case, as `HeaderMap::insert` with a `&'static str` requires (`HeaderName::from_static` panics otherwise), and the crate's test now checks it with the other lower-case names.

No alias: an operator who sets `--auth-mode-header` or `AUTH_MODE_HEADER` still picks any name, but without them the old name picks no mode, and the engine sends only the new connector name header.

## Does a connector read the connector name header?

No reader found. `crates/custom-connector` and `crates/custom-connector-ndc-v01` never read it. On GitHub, a code search for the old name finds only the engine's own `ndc.rs` (upstream and one fork); the default branches of `hasura/ndc-postgres`, `hasura/ndc-sdk-rs` and `hasura/ndc-spec` do not name it. Code search covers default branches only, so the pinned `ndc-postgres` image (`docker-compose.yaml`) is not checked commit by commit; nothing in its default branch suggests it ever read the header. Renamed anyway, as the ticket asks.

## One upstream-prefixed header is still sent: the NDC version header

Every connector request also carries `X-Hasura-NDC-Version` (`0.1.0` or `0.2.0`), set in `crates/execute/src/ndc/client.rs` from `ndc_models::VERSION_HEADER_NAME`. That name is defined by the NDC specification, not by the engine: `ndc-sdk-rs` reads it and rejects a request whose version the connector does not support (and does nothing when it is absent). Renaming it would make connectors ignore it; dropping it would lose that check. This ticket names only the two headers above, so it is unchanged, and the connector test below allows it by name and fails on any other upstream-prefixed header. Whether ADR 0003 covers protocol headers defined by a third-party spec is a question for Paul, asked on [#16](https://github.com/pyowell/mokeql/issues/16).

## Tests

- `crates/engine/tests/mokeql_names.rs` (offline, from #14) gains four tests. Three go through the engine's own router, built with `mokeql_brand::AUTH_MODE_HEADER` as the binary is by default:
  - `the_x_mokeql_auth_mode_header_picks_the_alternative_mode`: the test auth config (JWT) plus an alternative `noAuth` mode `guest` that runs as `editor`; `X-MokeQL-Auth-Mode: guest` with no token sees `editor`'s root fields.
  - `the_upstream_auth_mode_header_does_not_pick_the_alternative_mode`: the old header set to `guest`, with a JWT, runs in the default JWT mode as `user`.
  - `connector_requests_carry_x_mokeql_connector_name_and_no_upstream_header`: the test metadata's connector `db` is served from the test process, which records the headers of the `/query` it gets. The query returns `{ "notes": [] }`; the one request carries `x-mokeql-connector-name: default:db` and no other upstream-prefixed header than the NDC version header above.
  The names are spelled out in the test, not taken from `mokeql-brand`, so a change clients would notice fails it.
- `the_binary_defaults_the_auth_mode_header_to_x_mokeql_auth_mode`, in the same file: runs the built `engine` binary with `--help` (and `AUTH_MODE_HEADER` removed from its environment), which must show `[default: X-MokeQL-Auth-Mode]` and not the old name. It runs the binary rather than sitting in `main.rs` as a unit test, so that upstream file changes only in its notice, the default and the doc line.
- `mokeql-brand`: `CONNECTOR_NAME_HEADER` joins the lower-case `x-mokeql-*` check, and a new test checks `AUTH_MODE_HEADER` is `x-mokeql-*` in any case.

## Tests that broke, and what changed in them

None broke, and none changed. The engine and graphql-ws test harnesses (`crates/engine/tests/common.rs`, `crates/graphql/graphql-ws/tests/common.rs`) pass the old auth mode header name to the state they build; no test there sends that header, so nothing breaks, and they keep upstream's text until phase B (spec 08, "Only tests that break get updated in phase A").

## Upstream files changed

All with the notice: `crates/engine/bin/engine/main.rs`, `crates/execute/src/ndc.rs`, `crates/execute/Cargo.toml` (depends on `mokeql-brand`), and `crates/engine/Cargo.toml` (notice reason extended; it now depends on `mokeql-brand`). `Cargo.lock` gains the two dependency lines. With these, 38 upstream files carry a notice (35 before), 39 with `Cargo.lock`, against phase B's trigger of about 50.

## Brand counts

`cargo xtask brand-check` passes. `main.rs` goes from 2 to 0 and `ndc.rs` from 2 to 1 (its `hasura_authn_core` import, a phase B crate name); their `brand-allowlist.toml` limits are left as they are, as renames need, so parallel rename tickets do not conflict there. `mokeql_names.rs` stays at 1: the old names in the new tests are built from its existing upstream-prefix constant, and the NDC version header is named through `ndc_models`.

## Left for other tickets

- Docs that name the old auth mode header: `changelog.md` (upstream history, to become `UPSTREAM-CHANGELOG.md`) and `rfcs/support-for-multiple-auth-configs.md`.
- The test harnesses' old auth mode header name (above), until phase B.
