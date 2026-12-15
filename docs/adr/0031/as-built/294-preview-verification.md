# As built: preview deployment, isolation and latency

[ADR 0031](../../0031-mandatory-entitlement-stage.md) · [#294](https://github.com/pyowell/mokeql/issues/294) · [Management design](280-management-path-design.md) · [Listener guide](../../../preview-listener.md)

G6 exercises the G5 implementation at `66111c2`. Both passes completed
without a failed sample. Ordinary p50 was higher with the feature compiled
in. Variation between repeats was larger than the differences between
setups. Private MCP p99 reached **782 ms** on the second pass. Paul decides
whether to roll out.

## Defaults for Paul to confirm

### Reproduce on one sandbox

From a clean checkout, run the [opt-in exercise](../../../../scripts/preview-verification.rs)
on one isolated Linux sandbox. It needs two free loopback ports and the
repository toolchain. The loop selects only the ignored measurement.
Check for one passing test and both preview rows in each pass.

```sh
.github/boat/starts-left
.github/boat/run bash -ec '
  cargo build --locked --release -p engine --bin mokeql
  cp target/release/mokeql target/ordinary
  cargo build --locked --release -p engine --bin mokeql --features private-preview
  cargo test --locked --release -p engine --features private-preview --lib --no-run
  for pass in 1 2; do
    taskset -c 1 cargo test --locked --release -p engine --features private-preview --lib \
      verify_preview_deployment_and_cost -- --ignored --nocapture
  done
'
```

One x86-64 Linux VM with 8 virtual CPUs and 16 GiB RAM. The client and
synthetic connector share CPU 1. Each ordinary engine process runs on CPU 0.
No remote issuer, database, fleet or external traffic generator. The test
generates its CA, certificates, CRL, signed tokens, grants, release pins,
protected journals and synthetic memberships at run time.

### Ordinary requests

Each round starts three fresh release processes, one at a time. In each
pass the order is abc, cba, bca, acb, cab, bac. All three use the same auth v4 policy,
public JWT, approved release, file provider, warm entitlement cache and
per-model catalog. Access audit and result caching are off. In c the
private listener must announce readiness before warm-up and receives no
requests until measurement ends.

The [closed-loop client](../../../../crates/latency-harness/src/load.rs)
alternates a GraphQL Notes query returning two IDs via a loopback connector
and modern MCP `tools/list` over HTTP/1.1 keep-alive. Concurrency is one.
Discard 500 warm-ups per endpoint per process, then require 5,000 successful
samples per endpoint, 60,000 per cell over two passes. Time from client
send through the last response byte. Report the median of the per-round
[nearest-rank](../../../../crates/latency-harness/src/stats.rs) percentiles,
with each arm's minimum–maximum in parentheses. The repeat range is an
empirical noise band on this machine. It gives no statistical guarantee.

All values are client-observed microseconds, rounded after aggregation.
The first two columns of measurements summarize six rounds each. The last
two summarize all twelve. The second pass repeats the entire sequence on
the same VM because the first pass showed large swings in both directions.

| Path | Setup | First p50 / p99 | Repeat p50 / p99 | p50 (range) | p99 (range) |
|---|---|---:|---:|---:|---:|
| `/graphql` | a · feature absent | 357 / 2,782 | 338 / 2,262 | 338 (308–398) | 2,426 (1,510–3,500) |
| `/graphql` | b · built, unconfigured | 368 / 3,047 | 352 / 2,136 | 359 (307–641) | 2,393 (1,604–5,703) |
| `/graphql` | c · configured, idle | 361 / 2,969 | 368 / 2,369 | 365 (312–447) | 2,521 (1,537–3,800) |
| `/mcp` | a · feature absent | 175 / 1,554 | 163 / 1,221 | 163 (146–198) | 1,263 (792–2,036) |
| `/mcp` | b · built, unconfigured | 180 / 1,616 | 171 / 1,098 | 175 (147–279) | 1,303 (837–3,301) |
| `/mcp` | c · configured, idle | 174 / 1,508 | 178 / 1,324 | 177 (151–212) | 1,365 (798–2,127) |

Relative to a, b's p50 rose 6.1% on GraphQL and 7.1% on MCP. Its p99
changed by −1.4% and +3.1%. For c, p50 rose 7.9% and 8.4%, and p99
rose 3.9% and 8.1%. Even paired within rounds, b's GraphQL p50 ranged
from 15.3% faster to 61.3% slower than a. Both p50 comparisons for b
were slower in seven rounds and faster in five. No median moved outside
the feature-free repeat band. These observations cannot rule out a small
disabled-path cost. G6 itself adds no work to either binary. Only test
modules changed in the engine.

To separate build effects from machine drift, repeat with an extra copy
of a as a control and shorter interleaved blocks. If the increase persists
only in feature builds, profile ordinary dispatch and move any shared
preview preparation identified there behind configured listener startup.

### Successful private requests

Production issuer policy rejects loopback. The production process in c
proves startup and refusal behavior. It never contacts an issuer.
For successful requests the release-mode engine test uses the
[G5 fixture](../../../../crates/engine/src/state/entitlements/preview/tests.rs)
with its test-only HTTP issuer on loopback. The client, private listener,
issuer and connector run together on CPU 1. Each timed POST includes a
fresh TCP connection, non-resuming TLS 1.3 mutual authentication, JWT and
grant checks, two issuer calls, both entitlement resolutions, operator
access audit and five durable preview phases through the last response byte.
The synthetic issuer also checks the journal for intent. Certificate
generation, startup, request construction and JSON validation are outside
the timer. These numbers do not predict remote identity or storage costs.

In each pass 50 fresh gateways each handle ten requests under the unmodified
limiter. Discard one GraphQL and one MCP warm-up, then alternate four
measured pairs. Pool 200 successful timings per path per pass. A refusal, unexpected
row or tool, or missing success record fails the exercise. At this sample
size p99 is the third slowest observation.

| Private request | First p50 / p99 (ms) | Repeat p50 / p99 (ms) |
|---|---:|---:|
| `/graphql` · one shared row | 19.542 / 46.995 | 16.781 / 252.226 |
| `/mcp` · one shared tool | 16.683 / 42.277 | 16.509 / 782.262 |

The two p99 values per path show how unstable the tail was. The client
clock cannot attribute those stalls. A follow-up could time journal sync,
issuer calls and TLS separately in the fixture while keeping every durable
acknowledgement and the admission limit intact.

### CI and rollout

The existing 3% instruction gate compares the merge base and head in CI.
It measures ordinary code. It does not qualify private reads or substitute
for client timing. Keep the gate and default checks. G5 proposes adding
a feature build, all-targets Clippy and offline tests to that job after
addressing existing warnings. The timing exercise stays manual.
The [G5 threat-model questions](292-read-previews.md#threat-model) remain
open, including source attribution, deployment trust and journal access.

## Isolation checklist

- **Deployment and replay.** The exercise checks the binary's CLI surface,
  public health, refusal of TCP on the default private port in a and b,
  and separate public HTTP and private mTLS ports in c. It replays private
  credentials at both public routes and tries to supply a target with
  ordinary credentials. No public probe may change the preview journal.
  Without a client leaf no HTTP response arrives. Without signed preview
  scope both paths return empty 403s and record policy refusals.
  [G4 transport tests](../../../../crates/engine/src/state/entitlements/preview/transport_tests.rs)
  cover revoked, foreign and expired leaves and private rejection of public
  routes. Deployment owners still have to verify ingress and proxy rules.
- **Publication and revocation.** [G2 reload tests](../../../../crates/engine/tests/metadata_reload.rs)
  cover pin drift and an unavailable private listener. The
  [rollback tests](../../../../crates/engine/tests/release.rs) cover failed
  probes and expiry. [G7](../../../../crates/engine/src/state/entitlements/release/operator_grants/tests.rs)
  proves restored metadata cannot restore revoked grants.
  [G8](../../../../crates/engine/src/state/entitlements/issuer_lookup/tests.rs)
  checks exact tenant and role evidence. G4's
  `pending_reads_are_fenced_by_grant_removal_and_metadata_retirement`
  exercises both fences.
- **Results.** The exercise requires only ID 9 from the intersection of
  `[7, 9]` and `[9, 12]`, only the common Notes tool, private no-store headers
  and no ETag. It probes the same generation's public routes after successful
  previews. [G5 read tests](../../../../crates/engine/src/state/entitlements/preview/tests/reads.rs)
  include `preview_bypasses_warm_public_results_and_never_populates_them`
  with a real opt-in cache, separate operator and target hits and two
  different preview results. They also cover both eras, both tool modes and
  indirect writes. G6's `a_lifecycle_plugin_disables_both_preview_reads_before_dispatch`
  adds a pre-parse hook and requires policy denials before dispatch.
- **Audit and signals.** The exercise searches process output, default
  metrics and protected records for synthetic canaries. The protected
  journal deliberately identifies both principals and roles. It must
  exclude bearer tokens, query and result data and session values.
  Only the operator appears in access audit. G3's
  `both_target_decisions_are_exclusive_to_preview_even_when_access_audit_is_on`
  covers both target outcomes. [Journal tests](../../../../crates/engine/src/write_journal/access/preview/tests.rs)
  cover anonymous overflow and withholding on storage faults. The
  [transport](../../../../crates/engine/src/state/entitlements/preview/transport.rs)
  disables tracing for private connection work. No external trace collector
  or source-side logging policy was tested.
