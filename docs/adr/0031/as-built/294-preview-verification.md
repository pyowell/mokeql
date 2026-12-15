# As built: preview deployment, isolation and latency

[ADR 0031](../../0031-mandatory-entitlement-stage.md) · [#294](https://github.com/pyowell/mokeql/issues/294) · [Management design](280-management-path-design.md) · [Listener guide](../../../preview-listener.md)

G6 exercises the G5 implementation at `66111c2`. With preview compiled
but unconfigured, ordinary p50 rose **2.18% on GraphQL** and **5.11% on
MCP**. Configured and idle, it rose **2.08%** and **2.84%** respectively.
All combined medians stayed within the corresponding feature-free repeat
ranges. Both passes completed without a failed sample. Paul decides rollout.

## Defaults for Paul to confirm

### Reproduce on one sandbox

From a clean checkout, run the [opt-in exercise](../../../../scripts/preview-verification.rs)
on one isolated Linux sandbox. It needs two free loopback ports and the
repository toolchain. One invocation runs both passes. Check for one
passing test and the two Markdown tables after the raw `G6` lines.

```sh
.github/boat/starts-left
.github/boat/run bash -ec '
  cargo build --locked --release -p engine --bin mokeql
  cp target/release/mokeql target/ordinary
  cargo build --locked --release -p engine --bin mokeql --features private-preview
  cargo test --locked --release -p engine --features private-preview --lib --no-run
  taskset -c 1 cargo test --locked --release -p engine --features private-preview --lib \
    verify_preview_deployment_and_cost -- --ignored --nocapture
'
```

One x86-64 Linux VM with 8 virtual CPUs and 16 GiB RAM. The client and
synthetic connector share CPU 1. Each ordinary engine process runs on CPU 0.
No remote issuer, database, fleet or external traffic generator. The test
generates its CA, certificates, CRL, signed tokens, grants, release pins,
protected journals and synthetic memberships at run time. Allow 12 seconds
for engine readiness and 12 seconds per verification client request.

### Ordinary requests

Setup **a** omits `private-preview`. Setup **b** compiles it in and leaves
it unconfigured. Setup **c** uses the same binary as b with preview
configured and idle. Each round starts three fresh processes, one at a
time. Both passes run abc, cba, bca, acb, cab, bac. All three use the same auth v4 policy,
public JWT, approved release, file provider, warm entitlement cache and
per-model catalog. Access audit and result caching are off. In c the
private listener must announce readiness before warm-up and receives no
requests until measurement ends.

The [closed-loop client](../../../../crates/latency-harness/src/load.rs)
alternates a GraphQL Notes query returning two IDs via a loopback connector
and modern MCP `tools/list` over HTTP/1.1 keep-alive. Concurrency is one.
Discard 1,000 warm-ups per process (500 per endpoint), then require 5,000 successful
samples per endpoint, 60,000 per cell over two passes. Time from client
send through the last response byte. Report the median of the per-round
[nearest-rank](../../../../crates/latency-harness/src/stats.rs) percentiles,
with each arm's minimum–maximum in parentheses. The repeat range is an
empirical noise band on this machine. It gives no statistical guarantee.

The harness prints the following tables directly. Ordinary timings are in
microseconds. Each pass column summarizes six rounds. The combined columns
use all twelve per-process percentiles. For an even count, the median is
the midpoint of the two middle values. The last column gives the change
from a for each path, `100 × (median / median_a − 1)`. The harness computes
it in nanoseconds before rounding the displayed timings.

| Path | Setup | First p50 / p99 | Repeat p50 / p99 | p50 (range) | p99 (range) | vs a, p50 / p99 |
|---|---|---:|---:|---:|---:|---:|
| `/graphql` | a | 220 / 458 | 214 / 457 | 216 (198–226) | 457 (433–536) | — |
| `/graphql` | b | 218 / 478 | 226 / 477 | 220 (208–253) | 477 (441–607) | +2.18% / +4.42% |
| `/graphql` | c | 219 / 466 | 221 / 486 | 220 (213–228) | 472 (454–502) | +2.08% / +3.18% |
| `/mcp` | a | 102 / 261 | 99 / 262 | 100 (90–105) | 262 (254–303) | — |
| `/mcp` | b | 104 / 270 | 108 / 273 | 105 (98–117) | 272 (262–349) | +5.11% / +3.69% |
| `/mcp` | c | 103 / 266 | 103 / 271 | 103 (99–109) | 270 (263–285) | +2.84% / +2.96% |

Both feature setups had higher combined medians on both paths. The
GraphQL p50 comparison changed direction between passes. Both MCP
percentiles were higher in each pass. MCP p50 for b rounds to the top
of a's 90–105 µs band and lies just inside it before rounding. Some
individual processes exceeded a's range, including b's 349 µs MCP p99.
The combined differences fit within this VM's observed variability.
The consistent direction on MCP merits a check with a second copy of a
as a control before attributing the difference to the feature. If that
control stays flat, profile the public dispatch path in the two builds.

This run replaces an earlier measurement whose absolute timings did
not reproduce in review. The cause of the variation across VMs is
unknown. The [raw readings](#raw-readings) below let readers check the
arithmetic independently of whether another VM yields the same times.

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

In each pass 50 fresh gateways each handle five pairs of requests under
the unmodified ten-request limit. Discard one warm-up pair, then alternate four
measured pairs. Pool 200 successful timings per path per pass. A refusal, unexpected
row or tool, or missing success record fails the exercise. At this sample
size p99 is the third slowest observation.

| Private request | First p50 / p99 (ms) | Repeat p50 / p99 (ms) |
|---|---:|---:|
| `/graphql` | 5.015 / 6.742 | 5.108 / 12.131 |
| `/mcp` | 4.989 / 8.945 | 4.878 / 11.280 |

Private p50 stayed close to 5 ms on both paths. The repeat had higher
p99 on both, reaching 12.131 ms on GraphQL. With 200 readings per path
per pass, a few requests can move p99 considerably. These two passes
describe the synthetic fixture on this VM.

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
  and separate public HTTP and private mTLS ports in c. It matches the
  engine's file descriptors against both Linux TCP listener tables, requiring
  exactly the expected loopback sockets. Both public routes must return 400
  for the private bearer even with valid public requests, including a full
  MCP JSON-RPC envelope. The same requests must succeed with the public
  bearer. The exercise also tries to supply a target with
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
  checks pre-parse, pre-NDC-request and pre-NDC-response hooks separately
  and requires policy denials before dispatch.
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

## Raw readings

2026-12-15 UTC · x86-64 Linux · 8 virtual CPUs · 16 GiB RAM.

Each ordinary line represents one release process. Each preview line
pools one pass across its fresh gateways. `n` is per path and each pair
is p50/p99 in nanoseconds. These are the harness's `G6` lines in order.

```text
G6 orders=abc,cba,bca,acb,cab,bac warmups=1000 samples_per_path=5000 gateways=50 pairs=5 timeout=12s
G6 pass=1 round=1 arm=a n=5000 graphql_ns=197925/441327 mcp_ns=90125/259106
G6 pass=1 round=1 arm=b n=5000 graphql_ns=252776/606534 mcp_ns=114961/349069
G6 pass=1 round=1 arm=c n=5000 graphql_ns=221260/475558 mcp_ns=104316/275931
G6 pass=1 round=2 arm=c n=5000 graphql_ns=227459/498322 mcp_ns=108592/284163
G6 pass=1 round=2 arm=b n=5000 graphql_ns=222732/486574 mcp_ns=105797/275050
G6 pass=1 round=2 arm=a n=5000 graphql_ns=220849/470531 mcp_ns=103514/265105
G6 pass=1 round=3 arm=b n=5000 graphql_ns=216793/470481 mcp_ns=103394/268930
G6 pass=1 round=3 arm=c n=5000 graphql_ns=217734/460796 mcp_ns=102483/263422
G6 pass=1 round=3 arm=a n=5000 graphql_ns=218326/459865 mcp_ns=101150/257583
G6 pass=1 round=4 arm=a n=5000 graphql_ns=213608/449170 mcp_ns=98086/258244
G6 pass=1 round=4 arm=c n=5000 graphql_ns=216202/462249 mcp_ns=100219/264374
G6 pass=1 round=4 arm=b n=5000 graphql_ns=218115/460816 mcp_ns=101902/266427
G6 pass=1 round=5 arm=c n=5000 graphql_ns=212717/464322 mcp_ns=98587/263572
G6 pass=1 round=5 arm=a n=5000 graphql_ns=223072/456210 mcp_ns=105367/263252
G6 pass=1 round=5 arm=b n=5000 graphql_ns=218105/452254 mcp_ns=104145/262731
G6 pass=1 round=6 arm=b n=5000 graphql_ns=214399/486285 mcp_ns=99678/270774
G6 pass=1 round=6 arm=a n=5000 graphql_ns=225506/527937 mcp_ns=103804/303081
G6 pass=1 round=6 arm=c n=5000 graphql_ns=220208/467617 mcp_ns=102934/267428
G6 pass=1 preview n=200 graphql_ns=5015166/6742390 mcp_ns=4988646/8944504
G6 pass=2 round=1 arm=a n=5000 graphql_ns=210875/456190 mcp_ns=98627/258225
G6 pass=2 round=1 arm=b n=5000 graphql_ns=207930/440977 mcp_ns=98147/262070
G6 pass=2 round=1 arm=c n=5000 graphql_ns=220188/492665 mcp_ns=102193/272576
G6 pass=2 round=2 arm=c n=5000 graphql_ns=224234/501828 mcp_ns=104636/284544
G6 pass=2 round=2 arm=b n=5000 graphql_ns=251865/544311 mcp_ns=116994/311955
G6 pass=2 round=2 arm=a n=5000 graphql_ns=222282/535949 mcp_ns=103284/288921
G6 pass=2 round=3 arm=b n=5000 graphql_ns=217164/451293 mcp_ns=102813/263814
G6 pass=2 round=3 arm=c n=5000 graphql_ns=213248/455770 mcp_ns=99759/263132
G6 pass=2 round=3 arm=a n=5000 graphql_ns=202362/432775 mcp_ns=94001/253759
G6 pass=2 round=4 arm=a n=5000 graphql_ns=216663/457923 mcp_ns=100090/262762
G6 pass=2 round=4 arm=c n=5000 graphql_ns=215572/454428 mcp_ns=99999/269692
G6 pass=2 round=4 arm=b n=5000 graphql_ns=227589/509310 mcp_ns=108051/287589
G6 pass=2 round=5 arm=c n=5000 graphql_ns=228291/491664 mcp_ns=108331/274730
G6 pass=2 round=5 arm=a n=5000 graphql_ns=214770/463161 mcp_ns=99649/262992
G6 pass=2 round=5 arm=b n=5000 graphql_ns=224626/477753 mcp_ns=108212/273388
G6 pass=2 round=6 arm=b n=5000 graphql_ns=226377/476812 mcp_ns=110245/273097
G6 pass=2 round=6 arm=a n=5000 graphql_ns=212317/447408 mcp_ns=99228/261751
G6 pass=2 round=6 arm=c n=5000 graphql_ns=222231/480527 mcp_ns=103925/270334
G6 pass=2 preview n=200 graphql_ns=5108060/12131338 mcp_ns=4878478/11279507
```
