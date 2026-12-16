# As built: single-node working-set measurements and defaults

[ADR 0029](../../0029-mcp-working-sets.md) · [#299](https://github.com/pyowell/mokeql/issues/299) · [HTTP pages](298-http-working-set-pages.md) · [Postgres leases](297-vendored-postgres-connector.md)

## Scope

One owner node. The routed hop, misroutes and the recreate burst after owner
loss are excluded because multi-node coordination is deferred. No fleet run.
The **stock binary cannot enable working sets**. It has no synchronized owner
authority. Only the opt-in test host supplies one. Missing any required
limit still disables private operations, even in that host. No production
code, query path, CI job or instruction threshold changes.

B denotes the in-memory store. C denotes the vendored Postgres connector
with temporary tables. The configured host has one owner node in both cases.

## Defaults for Paul to confirm

**Set no new defaults.** The unloaded control itself shed at the proposed
capacity floor. There is no measured rated-load budget to divide among
owners. The following values are test inputs. Each named pair below
reports ordinary p50/p99 and remaining memory with and without the private
work. The refusal table gives the wire result. Paired changes for a group
of limits cannot identify the independent cost of one member.

| Limit | Decision and evidence |
|---|---|
| Page size | Keep existing 100, range 1–1,000. B/C first and max measure both ends of typical demand. At 1,000 rows the p99 was 721/6,815 µs respectively. Both quota pairs check 0 and 1,001 refuse. No new recommendation. |
| Idle and cursor | Keep existing 900 s sliding idle, no separate cursor TTL. B/C include continuation retries. Two 899 s advances renewed, 900 s invalidated both URIs. A hard owner deadline or revocation wins. No wall-clock soak at 900 s. |
| `setRows`, `setBytes` | Both **UNSET**. The quotaB/C pairs exercise 1,000 rows and 32,768 bytes together and each +1 separately. Peak scratch observations cover only the tested shapes. |
| `principalSets`, `principalRows`, `principalBytes` | All **UNSET**. The same pairs test 3, 1,001 and 32,782 respectively and one over each. Three slots consumed half the smaller node. No fair share demonstrated. |
| `nodeBytes`, node set count | **UNSET**. Count derives from reservations. B16/C16 and nodeB/C test 16 MiB and six slots. B/C and the connection screen test 64 MiB with up to 27 memory sets or eight spilled sets. Further attempts refused. Only 64 MiB ran at the floor. It failed. |
| `memoryThreshold` | **UNSET**. B stays in memory through 32,768 bytes. C crosses at 4,097 + 1. The unpaired case refuses there. C saves were slower at 500/s. No safe crossover measured. |
| `maxLeases` | **UNSET**. B explicitly uses zero. C reaches eight. The engineLeases pair refuses the ninth while the connector still permits ten. Each admitted lease costs a database session. |
| Connector `leases`, `rows`, `bytes`, `total_rows`, `total_bytes` | All **UNSET**. C runs with 10, 1,000, 32,768, 8,000 and 262,144. Independently lower each binding limit to 2, 128, 4,097, 256 and 8,194 in the corresponding refusal pair. No database saturation margin established. |
| Connector renewal deadline `seconds` | **UNSET**. C uses 960 s. The expiry pair uses 3 s. Renewals every 2 s succeeded in the separate probe, 3.1 s idle failed closed. A 151 µs p99 for prepare and local signal cannot bound acknowledgment or orphan retention. |

Keep explicit roles, lifetime authority and source qualification. No new
timeout or scratch defaults. The existing 900 s create bound, five-second
lease I/O bound, 1–86,400 s connector range and quarter-TTL sweep capped
at 30 s were not individually qualified. With these inputs a connector
response is bounded at 69,632 bytes and each slot reserves 32 times that
(2,228,224 bytes) for HTTP work, plus separate page and store charges.
The [store](../../../../crates/engine/src/mcp_route/owner/store.rs) also
charges staging and in-flight worker buffers. Keep those reservations.
Measured peaks omit warm cache and overlapping reload pressure, and the
short runs do not establish allocator or overload margin. Keep the
exercise manual and the instruction gate at 3%.

## Reproduction

Run the [exercise](../../../../scripts/working-set-defaults/mod.rs) manually
on one isolated large Linux sandbox. The [test target](../../../../crates/engine/tests/working_set_defaults.rs)
requires the existing `postgres-leases` feature. Only the arithmetic test
runs without an explicit ignored-test selection there. Run the groups
serially. They share loopback ports, each with a fresh disposable database.
A process signal, failed container command or failed client setup invalidates
the measurement. Never count those as product refusals.

The production source and lockfiles on this branch match the measured
base `f2d48c264`. Copy the base binary before building the candidate.
For a repeat on this tests-only diff the same production checkout suffices
for both builds. If production changes, stage the base separately.

```sh
.github/boat/starts-left
.github/boat/run bash -ec '
  export CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16
  cargo build --locked --release -p engine --bin mokeql
  cp target/release/mokeql target/base
  cargo build --locked --release -p engine --bin mokeql
  cp target/release/mokeql target/candidate
  (cd connectors/postgres && cargo build --locked --release --bin mokeql-postgres)
  docker pull postgres:16
  cargo test --locked --release -p engine --features postgres-leases --test working_set_defaults
  for group in pairs limits connections boundaries; do
    taskset -c 2-3 cargo test --locked --release -p engine --features postgres-leases \
      --test working_set_defaults "sizing::measure_$group" -- --ignored --exact --nocapture
  done
'
```

Measured 15–16 December 2026 UTC on x86-64 Linux, 8 vCPUs, nominal 16 GiB.
Release, 16 codegen units,
engine Rust 1.94.1 and vendored v3.1.1 connector Rust 1.99.1. CPUs 0–1
run the engine, 2–3 the client, 4–5 the connector, 6–7 Postgres 16.
The connector's normal pool has 50 connections, the server allows 100.
Each live lease uses a separate pinned session. No external source, real
credentials or real data. The generator signs distinct issuer-bound JWTs
using a fresh key and creates a new database password. Cache policies
are absent. The host uses the engine's serve loop and admission layer.
It counts requested live bytes around mimalloc as in the H3 test, so
its timing includes metering. The two stock builds have ordinary mimalloc.
The test target also has the workspace's differential GraphQL checks.

Use the connector's synthetic Chinook fixture with the variables workload's
permissions and v0.2 connector definition. Replace track names with controlled
UTF-8 widths. In ascending key order the first 128 names take 4,097 compact
array bytes, shifting by one row adds one byte, and the first 1,000 take
32,768. Two individual wide names exercise that same limit and one byte over.
A separate holder role sees this synthetic population. The ten ordinary
roles keep their original row filters.

## Ordinary traffic

The [client](../../../../scripts/working-set-defaults/traffic.rs) uses
`fleet.json` seed 134, Zipf exponent 1, session-specific filter values,
the five GraphQL operations and four authorized `mcp_twins.json` calls.
Four of every five requests use GraphQL, rotating the four twins on the
fifth. The depth-two query has no per-model twin. The harness draws one
fresh variable in ten per operation, resetting the sequence for matched
steps. This targets a 90/10 variable mix. No tier hit counters were
collected. Each session owns a TCP connection. Open-loop times include send
lag from the scheduled exponential arrival through the last byte. Single
user and explicit private operations time client send through the last
byte. Check HTTP, GraphQL and MCP outcomes before counting a success.

### Paired trials

Six rounds. Each arm starts a fresh process. Reverse the order on alternate
rounds and rotate the starting point every two. Preconnect 100 HTTP/1.1
sessions with one successful request each, then send 100 more on one
connection. Offer 500 ordinary requests/s for two seconds. A shed request
fails this comparison. The three stock arms are main, a repeat of main
and the candidate. Their executables had the same SHA-256 digest
`160b00c737437d2931ec19e57c988f4b7739605244bd7c14b63685bc5ac7b7dd`.
The same-binary paired range is the empirical noise band.

B and C compare the same configured host with zero sets and with private
load. Suffix 16 means a 16 MiB cap with five held sets. Otherwise the
cap is 64 MiB with seven held sets. Each held set is at both row and
byte maxima. In each loaded arm another principal starts 16 sequential
cycles spaced 125 ms apart. Save 129 names, read the default first page,
follow and retry its continuation, read a held maximum page as its owner,
then drop the new set. These are HTTP operations. The 100-row and 1,000-row
reads include renewal. Each arm checks physical lease occupancy.

The script takes nearest-rank percentiles per round, then medians of
the six p50s and six p99s. For each percentile it computes
`100 × (trial / control − 1)` within each round before taking the median
and range. Timings use unrounded nanoseconds until display. At 16 samples
the private p99 is the maximum. It is especially noisy.

`Free MiB*` throughout is a conservative subtraction within a nominal
engine-only envelope. Subtract peak process RSS and the entire configured
cap, even where RSS already includes some of that cap. This does not
reserve VM space for the client, connector, database, kernel or allocator
growth. Positive space alone cannot establish safe capacity.

Each ordinary cell contains 832 GraphQL and 207 MCP samples per round.
All 68,574 ordinary requests succeeded across 66 processes. The stock
candidate's four paired medians fit within the repeat ranges. At 64 MiB,
B's GraphQL p50 rose 4.1%, above the repeat's +3.3% upper end. C's p50
fell, but comparing C directly with B shows a 5.2% higher GraphQL p99.
The distributions overlap and individual rounds swing in both directions.
These results support neither a speedup nor a safe crossover.

| Control → trial | Path | Control µs | Trial µs | Paired Δ p50 % [range] | Paired Δ p99 % [range] | Free MiB* |
|---|---|---:|---:|---:|---:|---:|
| base → repeat | graphql | 2721/4654 | 2753/4805 | +0.4% [-2.7,+3.3] | +0.3% [-7.0,+20.1] | 16313.3 |
| base → repeat | mcp | 2514/4302 | 2587/4191 | +3.6% [-2.1,+8.4] | -0.4% [-10.3,+13.4] | 16313.3 |
| base → head | graphql | 2721/4654 | 2718/4564 | -1.1% [-4.4,+9.5] | -1.0% [-7.7,+8.7] | 16315.2 |
| base → head | mcp | 2514/4302 | 2540/4290 | -0.9% [-6.5,+8.6] | +1.3% [-24.3,+7.8] | 16315.2 |
| idleB → B | graphql | 2797/4942 | 2815/4953 | +4.1% [-5.1,+10.8] | -0.9% [-12.2,+12.5] | 16264.0 |
| idleB → B | mcp | 2710/4577 | 2672/4745 | +4.0% [-5.3,+12.1] | +1.6% [-7.1,+9.8] | 16264.0 |
| idleC → C | graphql | 2981/5381 | 2812/5227 | -4.0% [-16.4,-0.9] | -1.6% [-15.0,+10.1] | 16262.8 |
| idleC → C | mcp | 2827/4890 | 2680/4800 | -3.6% [-16.5,+2.3] | -1.7% [-18.1,+9.8] | 16262.8 |
| idleB16 → B16 | graphql | 2849/4769 | 2743/4683 | -3.4% [-6.7,-0.3] | -2.2% [-4.4,+2.5] | 16312.0 |
| idleB16 → B16 | mcp | 2717/4626 | 2614/4452 | -4.7% [-8.0,+2.0] | -3.4% [-8.0,+26.8] | 16312.0 |
| idleC16 → C16 | graphql | 2757/4659 | 2681/5002 | -2.8% [-12.7,+6.7] | +3.3% [-10.1,+13.3] | 16310.7 |
| idleC16 → C16 | mcp | 2714/4610 | 2560/4656 | -5.7% [-19.7,+7.8] | +3.9% [-19.6,+12.7] | 16310.7 |
| B → C | graphql | 2815/4953 | 2812/5227 | -4.4% [-10.6,+9.6] | +5.2% [-10.5,+20.9] | 16262.8 |
| B → C | mcp | 2672/4745 | 2680/4800 | -3.1% [-13.8,+12.0] | +4.8% [-16.0,+18.5] | 16262.8 |

| Arm | Operation | n/round | p50 µs [range] | p99 µs [range] |
|---|---|---:|---:|---:|
| base | lag | 1039 | 1016 [994,1043] | 1948 [1887,1966] |
| repeat | lag | 1039 | 1037 [993,1051] | 1958 [1922,1987] |
| head | lag | 1039 | 1008 [991,1028] | 1965 [1946,1992] |
| idleB | lag | 1039 | 1015 [967,1043] | 1933 [1912,1990] |
| B | save | 16 | 1764 [1552,2261] | 2976 [2513,3598] |
| B | first | 16 | 337 [253,419] | 629 [502,757] |
| B | next | 16 | 257 [223,300] | 453 [342,556] |
| B | retry | 16 | 244 [203,274] | 516 [313,696] |
| B | max | 16 | 450 [420,496] | 721 [607,765] |
| B | drop | 16 | 261 [218,280] | 407 [354,609] |
| B | lag | 1039 | 1008 [982,1024] | 1983 [1937,2026] |
| idleC | lag | 1039 | 1017 [1004,1035] | 1957 [1897,1975] |
| C | save | 16 | 21286 [19983,22059] | 27190 [23168,31665] |
| C | first | 16 | 1697 [1539,1820] | 2747 [2342,3345] |
| C | next | 16 | 856 [773,1015] | 1861 [1425,1997] |
| C | retry | 16 | 784 [705,822] | 1960 [1458,2376] |
| C | max | 16 | 3856 [3557,4484] | 6815 [5939,7392] |
| C | drop | 16 | 282 [257,300] | 472 [414,776] |
| C | lag | 1039 | 994 [985,999] | 1962 [1926,2009] |
| idleB16 | lag | 1039 | 1019 [1014,1028] | 1974 [1944,1982] |
| B16 | save | 16 | 1525 [1396,1717] | 2894 [2391,3153] |
| B16 | first | 16 | 286 [265,359] | 614 [444,728] |
| B16 | next | 16 | 258 [232,285] | 458 [362,592] |
| B16 | retry | 16 | 222 [205,271] | 381 [265,443] |
| B16 | max | 16 | 456 [371,484] | 843 [519,2683] |
| B16 | drop | 16 | 233 [224,245] | 333 [289,562] |
| B16 | lag | 1039 | 1013 [984,1053] | 1964 [1949,2009] |
| idleC16 | lag | 1039 | 1015 [991,1026] | 1976 [1961,1982] |
| C16 | save | 16 | 20356 [17348,23543] | 25107 [20573,33099] |
| C16 | first | 16 | 1590 [1343,1962] | 2692 [2081,3713] |
| C16 | next | 16 | 828 [681,1033] | 1547 [1031,2862] |
| C16 | retry | 16 | 722 [663,825] | 1602 [1217,2080] |
| C16 | max | 16 | 3575 [3462,4215] | 6024 [4958,6988] |
| C16 | drop | 16 | 260 [236,335] | 423 [319,569] |
| C16 | lag | 1039 | 1002 [989,1066] | 1957 [1917,1985] |

Saving 129 names cost 1.764/2.976 ms in B and 21.286/27.190 ms in C
at the larger cap. For the first 100 rows the corresponding times were
0.337/0.629 and 1.697/2.747 ms. The smaller cap results also favor
memory for these rows. A spill trades more work and a dedicated database
session for fewer resident bytes. No measured point selects a threshold.

### Limits, retention and expiry

Race up to four creates at a time for 1, 10 and 100 of 100 synthetic
principals. Count admissions and refusals cumulatively, time 100 reads
of the first handle at each occupancy, verify every surviving handle,
then retry admission after release. The skew check holds three identical
sets on one HTTP pool, first as three principals and then as one.
The concentrated principal tries 97 more. Logical quotas include UTF-8,
commas and brackets even after spill. Empty sets take a slot and two bytes.

Warm a create, read and drop per shape before measuring one set against
the warmed empty store, including owner binding and tags. B reserves a
full 32 KiB prefix. In C force every nonempty shape above a two-byte
threshold and check identical ordered rows. The 4,097-byte transition
is a separate test. Count physical sessions from Postgres and sum temporary
relation file sizes including indexes. These file lengths exclude backend
heap and WAL. Cleanup times include launching the SQL probe and measure
the wait to confirm zero pinned sessions at the end of each check.

Alternate a one-row GraphQL query and a 100-row private page under file
grants. Discard 20 pairs, then time 100 with and without durable access
audit. Ordinary requests can hit the warm entitlement cache. Private
operations always resolve directly. Measure renewal preparation and the
local commit signal after an ordered read with 20 warm-ups and 200 samples.
The signal precedes remote acknowledgment. Test idle expiry with an
advanced engine clock, allowing 100 ms for asynchronous acknowledgments
before each jump. Test connector expiry separately with wall time. Closing
the authority signal models owner loss. A new publication swaps in the
new router before testing the old URIs.

| Scope | Last success | Refusal |
|---|---|---|
| Page | 1, omitted → 100, 1,000 | 0 and 1,001 PAGE_SIZE |
| Set | 1,000 rows and 32,768 B together | +1 row or +1 B TOO_LARGE |
| Principal | 3 slots, 1,001 rows, 32,782 B | each +1 QUOTA |
| Node | 16 and 64 MiB filled until refusal | next set CAPACITY |
| Spill | 4,097 B memory, 4,098 B leased | unpaired +1 B TEMP_UNSUPPORTED |
| Engine leases | 8 under 64 MiB | ninth CAPACITY |
| Connector | 2 leases, 128 rows, 4,097 B, totals 256 rows and 8,194 B tested independently | each +1 CAPACITY |
| Idle | 899 s twice | 900 s −32602 |
| Lease | 2 s three times | 3.1 s on 3 s TTL −32602 |
| Revocation and reload | handle and continuation | both −32602 |

The table abbreviates the stable tool codes by removing `WORKING_SET_`.
All expected tool refusals were HTTP 200, one error block and no structured
result. Every retained set in the occupancy sweep was still readable.
At 16 MiB, both variants admitted 1/1, 6/10 and 6/100. At 64 MiB,
B admitted 1/1, 10/10 and 27/100. C admitted 1/1, 8/10 and 8/100,
pinning eight sessions with 524,288 B of temporary relations. All other
attempts returned capacity. With 100 attempts by the same principal
both admitted three and returned quota 97 times. None of these shares
guarantees even 1% of 50,000 sessions a set.

At 64 MiB the 100-row page went from 125/199 µs to 108/175 µs for
one versus 27 sets in B. C went from 737/943 to 1,050/1,342 µs for
one versus eight. This small sweep includes contention and transport.
It cannot separate mutex cost or bound it at higher occupancy.

One and 1,000 names both added 33,830 live bytes in B. That includes
the preallocated prefix plus roughly 1,062 B at those two points.
Three sets added 101,490 B for either one or three principals on the same
pool. No independent principal or per-row slope was discernible there.
C added 4,536 and 5,848 B for the same two shapes, plus 32,768 and
147,456 B of database files. Its three-set samples varied by 16,864 B
with **more** heap for one principal. Treat this as noisy process state.
At the simultaneous maxima, incremental create/page peaks were
683,761/269,876 B for B and 677,360/268,004 B for C. Even after the
64 MiB sweep cleaned up, process RSS remained about 6.8/10.8 MiB above
the respective cold readings. No persistent reservation loss appeared
after unsupported spills, but the measured heap rose 760 B. This does
not prove zero retained allocations.

For B, file grants with audit off/on gave GraphQL 696/995 versus
1,662/4,871 µs and pages 206/377 versus 1,155/1,770 µs. For C,
GraphQL gave 602/785 versus 1,826/2,597 µs and pages 775/1,218 versus
1,930/3,559 µs. These single passes mix direct fills with warm ordinary
lookups. The new harness does not independently count hits or isolate
journal I/O. The direct lease prepare and commit signal took 77/151 µs.


### Connections and headroom

For the 50,000-connection screen, H1 and H2 in the output designate
HTTP/1.1 and HTTP/2. Each arm starts a new process. Zero uses B's
configuration with no sets. B and C fill the 64 MiB policy with maximum
sets until the next create refuses. Close private connections before
differencing. Read every held set at the end, then explicitly drop it.

The single-user reference on that same process sends one connecting
request, 200 more warm-ups and 1,000 timed requests. After five seconds idle
take the zero-connection reading. Connect the generated subjects in batches
of up to 24. Each must get a successful response. Wait another five seconds,
sample, run the steps, then sample again after five seconds idle. Use
`smaps_rollup` for RSS, the counting allocator for requested live heap,
process `VmHWM` for the peak and namespace-wide socket accounting for
TCP memory, including clients. Sampled RSS and the kernel high-water
counter have different precision. They can disagree slightly.

Per-session columns show (idle − zero) / 50,000 before and after traffic.
TCP shows zero, before and after. The projection multiplies the larger
incremental RSS by 500,000. It assumes linear growth. The second
figure adds ten copies of zero-connection RSS and the full cap per node.
This conservative illustration double-counts some held memory. Ten nodes
assume the proposed floor. An overloaded owner cannot borrow idle slots
from a neighbor.
The timing ratios compare the same arm's single user and 500/s light step.
Shed counts are HTTP 503s, never successful samples. Lag runs from the
scheduled start to the client attempting to send a successful request.
Single-user p50/p99 are in the raw lines.

This is a short rejection screen at 10%, 100%, 150%, 200% and back to 50%
of the **proposed floor**, three seconds each. A run drains outstanding
requests between steps. It cannot certify the full 10% staircase, 60 s
steady warm-up and steps, 300 s growth, sustained overload, five-second recovery, H6 or fleet
targets. No backend stage traces were collected. A slow step cannot be
attributed to the engine alone.

| Protocol | Held | RSS B/session | Heap B/session | TCP MiB | 500k marginal + fixed GiB* | Peak MiB | Free MiB* |
|---|---|---:|---:|---:|---:|---:|---:|
| H1 | zero 0 | 6654/5906 | 2904/3049 | 0/0/0 | 3.10 + 1.07 | 484 | 15836 |
| H1 | B 27 | 6562/5552 | 2902/3039 | 1/0/0 | 3.06 + 1.10 | 467 | 15853 |
| H1 | C 8 | 6765/5689 | 2903/3044 | 0/0/0 | 3.15 + 1.10 | 483 | 15837 |
| H2 | C 8 | 39673/40340 | 39311/39600 | 0/0/0 | 18.78 + 1.08 | 1983 | 14337 |
| H2 | B 27 | 40848/41503 | 39310/39601 | 0/0/0 | 19.33 + 1.10 | 2037 | 14283 |
| H2 | zero 0 | 40887/41493 | 39308/39595 | 0/0/0 | 19.32 + 1.08 | 2036 | 14284 |

| Protocol | Held | Offered/s | n | p50/p99 µs | × single | × light | Shed | Lag p99 µs |
|---|---|---:|---:|---:|---:|---:|---:|---:|
| H1 | zero 0 | 500 | 1483 | 3027/5578 | 3.57/3.62 | 1.00/1.00 | 0 | 1948 |
| H1 | zero 0 | 5000 | 12322 | 74630/101212 | 87.99/65.68 | 24.65/18.14 | 2778 | 1888 |
| H1 | zero 0 | 7500 | 11576 | 81632/104789 | 96.24/68.00 | 26.96/18.78 | 11015 | 2857 |
| H1 | zero 0 | 10000 | 11266 | 83546/116486 | 98.50/75.60 | 27.60/20.88 | 18905 | 18099 |
| H1 | zero 0 | 2500 | 7604 | 3148/8056 | 3.71/5.23 | 1.04/1.44 | 0 | 1754 |
| H1 | B 27 | 500 | 1483 | 2843/4801 | 2.17/1.97 | 1.00/1.00 | 0 | 1981 |
| H1 | B 27 | 5000 | 13560 | 67727/86275 | 51.75/35.37 | 23.82/17.97 | 1540 | 1593 |
| H1 | B 27 | 7500 | 13637 | 71171/91302 | 54.38/37.43 | 25.03/19.01 | 8954 | 3311 |
| H1 | B 27 | 10000 | 13723 | 70556/94443 | 53.91/38.72 | 24.82/19.67 | 16448 | 6417 |
| H1 | B 27 | 2500 | 7604 | 2861/6102 | 2.19/2.50 | 1.01/1.27 | 0 | 1774 |
| H1 | C 8 | 500 | 1483 | 2634/4388 | 2.36/2.13 | 1.00/1.00 | 0 | 1969 |
| H1 | C 8 | 5000 | 13892 | 66394/84584 | 59.48/41.03 | 25.20/19.28 | 1208 | 1563 |
| H1 | C 8 | 7500 | 13471 | 72402/90197 | 64.87/43.75 | 27.48/20.56 | 9120 | 3012 |
| H1 | C 8 | 10000 | 12522 | 75481/99527 | 67.63/48.28 | 28.65/22.68 | 17649 | 15278 |
| H1 | C 8 | 2500 | 7604 | 3299/8522 | 2.96/4.13 | 1.25/1.94 | 0 | 1804 |
| H2 | C 8 | 500 | 1483 | 2582/4250 | 2.12/1.91 | 1.00/1.00 | 0 | 1933 |
| H2 | C 8 | 5000 | 15100 | 32084/58379 | 26.33/26.24 | 12.43/13.73 | 0 | 1606 |
| H2 | C 8 | 7500 | 15323 | 63269/78682 | 51.93/35.36 | 24.50/18.51 | 7268 | 1825 |
| H2 | C 8 | 10000 | 14862 | 63955/86947 | 52.49/39.08 | 24.77/20.46 | 15309 | 11023 |
| H2 | C 8 | 2500 | 7604 | 2899/5518 | 2.38/2.48 | 1.12/1.30 | 0 | 1768 |
| H2 | B 27 | 500 | 1483 | 2970/5227 | 2.56/2.15 | 1.00/1.00 | 0 | 1890 |
| H2 | B 27 | 5000 | 13590 | 67208/88263 | 57.99/36.28 | 22.63/16.88 | 1510 | 2432 |
| H2 | B 27 | 7500 | 13938 | 68505/89342 | 59.11/36.73 | 23.07/17.09 | 8653 | 18778 |
| H2 | B 27 | 10000 | 13193 | 66298/94052 | 57.20/38.66 | 22.32/17.99 | 16978 | 25428 |
| H2 | B 27 | 2500 | 7604 | 3417/7484 | 2.95/3.08 | 1.15/1.43 | 0 | 1712 |
| H2 | zero 0 | 500 | 1483 | 2972/5026 | 2.29/2.19 | 1.00/1.00 | 0 | 1948 |
| H2 | zero 0 | 5000 | 12848 | 70363/101672 | 54.10/44.22 | 23.67/20.23 | 2252 | 1665 |
| H2 | zero 0 | 7500 | 12996 | 72262/93764 | 55.56/40.78 | 24.31/18.65 | 9595 | 5852 |
| H2 | zero 0 | 10000 | 12022 | 73020/107821 | 56.14/46.90 | 24.56/21.45 | 18149 | 16518 |
| H2 | zero 0 | 2500 | 7604 | 3130/6947 | 2.41/3.02 | 1.05/1.38 | 0 | 1745 |

At 5,000/s, 2,778 of 15,100 attempts shed in the HTTP/1.1 control and
2,252 in HTTP/2. Even the arm without shedding (HTTP/2 C) reached 26.24
times its single-user p99 and 13.73 times its light p99. No arm met the
1.05 ceiling. At 2,500/s shedding stopped, yet every p99 still exceeded
1.05 times light. High send lag at overload, including 25 ms in HTTP/2 B,
limits interpretation. Each protocol and occupancy ran once. The results
do not show that holding sets improves capacity.

HTTP/1.1 remained below 16,384 B per session. The HTTP/2 control and B
exceeded 40,960 B after traffic, by 533 and 543 B respectively. Heap
rose between readings across all six arms. Short-interval RSS growth was
below 10% of each protocol budget. This gives no long-run leak verdict.

At 50,000 sessions, 1%, 10% and 100% holding one set would require 500,
5,000 and 50,000 slots per node. Even distribution at the intended 10%
would require 50,000 slots across ten nodes. Ten copies of the larger policy would hold at most 270 in-memory or
80 spilled sets of the tested maximum shape. More concentrated ownership can exhaust one node sooner.
The largest projected engine footprint is about 20.43 GiB out of a
hypothetical 160 GiB across ten nodes, leaving about 139.57 GiB before
other processes and reserves. The capacity floor failed, so neither the
node count nor that headroom is established. No inference about H1
latency or H5 scaling follows.

### Ordinary traffic during refusals

Four more rounds per boundary, alternating order. Use fresh processes
with the same 100-session warm-up, 500/s mix and paired estimator. Run one
sequence starting 120 ms after scheduling the step. Use one second per
step except four seconds for the three-second lease expiry. Sample counts
are in the raw lines. Check the previously admitted handles after the
refusal, then release. Keep the physical SQL probes outside timed steps.

- quotaB and quotaC check page, set and principal limits together. The
  unpaired case checks a spill without a qualified source.
- nodeB and nodeC fill six slots at 16 MiB. engineLeases fills eight
  leases at 64 MiB. Each tries one more.
- The five connector quota cases and expiry force spill above two bytes.
  In quota cases set per-lease rows and bytes to 200 and 7,000, then
  override the named limit with the refusal table value. Hold the other
  connector settings fixed. Expiry tests both the original and continuation.

| Control → trial | Path | Control µs | Trial µs | Paired Δ p50 % [range] | Paired Δ p99 % [range] | Free MiB* |
|---|---|---:|---:|---:|---:|---:|
| idle-quotaB → quotaB | graphql | 2778/5540 | 2766/5192 | -1.2% [-3.6,+3.5] | -7.7% [-11.5,-3.0] | 16264.2 |
| idle-quotaB → quotaB | mcp | 2712/5453 | 2658/4971 | -1.1% [-3.4,+2.4] | -16.3% [-20.4,+14.7] | 16264.2 |
| idle-quotaC → quotaC | graphql | 2656/4914 | 2679/4750 | -1.3% [-8.6,+4.2] | -4.0% [-10.0,+16.2] | 16262.2 |
| idle-quotaC → quotaC | mcp | 2616/5379 | 2609/5323 | -3.7% [-7.9,+6.9] | -1.0% [-25.3,+38.3] | 16262.2 |
| idle-unpaired → unpaired | graphql | 2746/5020 | 2757/5125 | +1.4% [-1.3,+4.7] | +6.8% [-16.9,+10.4] | 16268.0 |
| idle-unpaired → unpaired | mcp | 2687/5435 | 2699/5212 | +2.4% [-3.2,+4.7] | -3.6% [-24.6,+36.1] | 16268.0 |
| idle-nodeB → nodeB | graphql | 2789/5143 | 2718/4961 | -2.4% [-6.0,+0.4] | -7.4% [-15.5,+11.5] | 16316.0 |
| idle-nodeB → nodeB | mcp | 2675/5760 | 2706/5066 | +1.6% [+0.0,+2.8] | -14.2% [-19.5,+11.5] | 16316.0 |
| idle-nodeC → nodeC | graphql | 2783/5099 | 2750/5340 | -2.0% [-4.9,+5.8] | +4.7% [-5.1,+10.8] | 16314.2 |
| idle-nodeC → nodeC | mcp | 2656/5069 | 2596/5791 | -2.2% [-5.8,+0.4] | +9.7% [+8.4,+43.8] | 16314.2 |
| idle-engineLeases → engineLeases | graphql | 2732/4525 | 2601/4903 | -4.9% [-8.5,+4.7] | +5.7% [+1.2,+10.6] | 16266.1 |
| idle-engineLeases → engineLeases | mcp | 2605/4342 | 2524/5233 | -5.0% [-8.2,+4.2] | +25.5% [+16.7,+42.3] | 16266.1 |
| idle-leases → leases | graphql | 2756/4964 | 2768/4632 | +0.5% [-9.7,+7.3] | -9.1% [-18.4,+10.9] | 16268.1 |
| idle-leases → leases | mcp | 2606/4377 | 2667/4532 | +2.4% [-9.7,+7.3] | -0.4% [-10.0,+18.2] | 16268.1 |
| idle-rows → rows | graphql | 3076/5242 | 3003/4950 | -1.9% [-9.1,+4.6] | +0.1% [-8.8,+4.3] | 16265.8 |
| idle-rows → rows | mcp | 2978/4764 | 2892/4602 | -2.3% [-10.7,+4.1] | -0.5% [-8.8,+4.9] | 16265.8 |
| idle-bytes → bytes | graphql | 2604/4569 | 2601/4605 | -0.1% [-12.5,+2.3] | -1.7% [-17.1,+4.9] | 16266.2 |
| idle-bytes → bytes | mcp | 2536/4414 | 2504/4264 | -1.8% [-15.2,-0.6] | -7.9% [-14.2,+24.7] | 16266.2 |
| idle-total_rows → total_rows | graphql | 2779/4793 | 2859/4968 | +3.0% [-7.4,+9.2] | +4.9% [-2.1,+9.6] | 16266.1 |
| idle-total_rows → total_rows | mcp | 2532/4459 | 2721/4728 | +3.3% [-1.3,+18.1] | +4.9% [-9.7,+21.2] | 16266.1 |
| idle-total_bytes → total_bytes | graphql | 2950/4831 | 2827/5129 | -5.6% [-9.9,-0.0] | +5.2% [-5.9,+13.5] | 16266.1 |
| idle-total_bytes → total_bytes | mcp | 2821/4603 | 2662/4581 | -6.8% [-10.1,+4.2] | -2.5% [-12.1,+13.8] | 16266.1 |
| idle-expiry → expiry | graphql | 2950/4988 | 3211/5428 | +6.0% [-1.1,+17.0] | +8.4% [-6.8,+12.3] | 16264.7 |
| idle-expiry → expiry | mcp | 2866/4910 | 3074/5214 | +4.6% [-3.2,+16.5] | +3.4% [+1.2,+10.5] | 16264.7 |

Each one-second arm had 430 GraphQL and 107 MCP successes, each expiry
arm 1,616 and 403. All 63,408 ordinary requests succeeded. At eight
leases plus a ninth attempt, ordinary MCP p99 rose in all four rounds
(+16.7% to +42.3%, median +25.5%). Even the low end exceeds the +13.4%
repeat high from the longer two-second trials. These short windows have
fewer tail samples. They measure the burst of creates, refusal, reads and
drops together. They cannot assign the increase to rejection handling.
The six-lease nodeC burst also raised MCP p99 in every round. A short
independent connector probe with little movement cannot justify a larger
engine allocation.

## Raw lines

The four invocations below use UTC, seed 134, bytes and nanoseconds unless
labeled otherwise. Times separated by a slash are p50/p99. Each `round`
starts a new block. Keep the original order, including reversed arms.

- Pairs list arm, peak RSS, then sample count and times for GraphQL,
  MCP and send lag. Loaded rows add save, first, next, retry, max and
  drop. Boundary pairs list only peak RSS and both ordinary paths.
- In limit probes false means memory and true means temp enabled.
  Shape lines give adapter, shape, rows, logical bytes, save/read times,
  live heap delta/create peak delta/page peak delta/retained heap delta,
  empty RSS/high water/retained RSS and leases/database bytes/cleanup ms.
  Peaks cover the interval between samples. The process high water is
  cumulative across shapes. A negative delta means less heap than at
  the paired baseline.
- Connection steps list protocol, arm, sets held, offered rate, successful
  count, times, shed count, successful-request lag p99 and RSS. Memory
  triples are logged as three successive readings in zero/before/after
  order. TCP can report zero even with active sockets. It is a kernel
  page counter, not a census of socket objects.

```text
E 2026-12-15T23:54:28Z seed=134
E round=1
E base 74125312 832:3038650/6488906 207:2932963/6505841 1039:1016027/1965557
E repeat 72069120 832:3093490/6155628 207:3034658/5832797 1039:1027804/1922325
E head 70189056 832:3037815/5987041 207:2882916/4927033 1039:1004687/1969249
E idleB 56233984 832:2829070/5331714 207:2720704/5726725 1039:966734/1911713
E B 58732544 832:3055508/5954733 207:2941322/5664359 1039:1024367/2023458 16:2117316/3598029 16:322429/640951 16:259002/516492 16:250680/627740 16:443722/706059 16:264140/609113
E idleC 56279040 832:2967123/5822341 207:2816306/5222772 1039:1014668/1897270
E C 58773504 832:2844865/5331422 207:2730589/5043802 1039:989981/1944955 16:21740988/27206164 16:1694846/2776155 16:814814/1996533 16:797207/2376119 16:3807998/7392146 16:279774/424313
E idleB16 55603200 832:2743637/4912211 207:2620813/4770333 1039:1028388/1970956
E B16 58503168 832:2735707/5033395 207:2607654/6050977 1039:1026210/1956160 16:1498780/2942757 16:264922/728003 16:232142/452986 16:204570/339485 16:370882/518806 16:234826/300595
E idleC16 56078336 832:2721532/4669926 207:2631289/5032247 1039:1025539/1970108
E C16 58388480 832:2740189/5289272 207:2620871/5349643 1039:992075/1979028 16:21511349/25926929 16:1625803/3712905 16:880524/2861605 16:824109/1716561 16:3989955/6171260 16:277400/444434
E round=2
E C16 58183680 832:2644599/5634079 207:2539069/5657250 1039:988636/1916670 16:20741014/26123450 16:1578551/2490383 16:869287/1526503 16:734753/1226979 16:3579503/6658548 16:245492/345644
E idleC16 55898112 832:2731002/5535583 207:2713438/5074852 1039:1017020/1961262
E B16 58028032 832:2771960/5160175 207:2720604/5540544 1039:995934/1949250 16:1716671/2390963 16:283960/590885 16:264841/399175 16:245863/360346 16:446267/2524696 16:229157/312935
E idleB16 54120448 832:2877822/5400427 207:2668555/5729779 1039:1018128/1980293
E C 58470400 832:2877119/6066239 207:2732369/5878520 1039:997832/1989306 16:21725454/27174673 16:1699025/2515772 16:1014508/1948733 16:770708/2189719 16:4012301/6801698 16:283410/509502
E idleC 55689216 832:2994302/5512072 207:2837351/5981585 1039:1019608/1975107
E B 58646528 832:2624388/5015737 207:2644874/4961918 1039:996092/1975802 16:1551792/2703498 16:293995/616915 16:239864/447128 16:209427/428079 16:420237/735074 16:217820/354357
E idleB 55607296 832:2765346/5710713 207:2699431/5339717 1039:1031062/1940635
E head 72093696 832:2662096/4877143 207:2523880/4410915 1039:1014382/1984790
E repeat 67629056 832:2721867/4959582 207:2539726/4957654 1039:1046083/1943240
E base 71708672 832:2747705/5014609 207:2595237/5198704 1039:1043353/1965150
E round=3
E idleB 53768192 832:2627702/4877410 207:2517152/4675983 1039:1029263/1990036
E B 58515456 832:2631501/4515135 207:2512182/4574323 1039:1011251/1937259 16:1562249/3086230 16:252963/502051 16:223008/341818 16:203438/313175 16:444594/625118 16:226092/368589
E idleC 55783424 832:2873268/4934460 207:2749789/4259240 1039:1035402/1960877
E C 59486208 832:2846224/5192488 207:2814101/4675948 1039:984859/2009411 16:22058639/31664655 16:1819589/3112810 16:1013747/1729623 16:810359/1458422 16:4484249/6828554 16:290100/414219
E idleB16 55496704 832:2861034/4600087 207:2688595/4315719 1039:1023018/1971582
E B16 58699776 832:2669863/4425777 207:2473311/4413195 1039:1015666/2009318 16:1396258/3138720 16:265182/569474 16:251031/362199 16:206844/264661 16:431344/545728 16:224470/368489
E idleC16 55762944 832:2782508/4562228 207:2714368/4057155 1039:1022141/1979136
E C16 58376192 832:2716696/4922338 207:2580031/4572863 1039:1066460/1948779 16:19971360/24287366 16:1546195/2080766 16:787124/1431161 16:663185/2079694 16:3570245/5876333 16:261266/319044
E base 73109504 832:2532340/4293658 207:2401809/3950853 1039:1016654/1933077
E repeat 69636096 832:2608812/4368017 207:2503344/4098891 1039:993440/1946673
E head 72151040 832:2773826/4468244 207:2608544/4168218 1039:990516/1961523
E round=4
E head 71782400 832:2633345/4146877 207:2430124/3984654 1039:1027975/1960841
E repeat 74125312 832:2784340/4943753 207:2635049/4182379 1039:1049426/1968710
E base 70103040 832:2694430/4116769 207:2431852/3697254 1039:1031436/1962633
E C16 59236352 832:2600352/4491436 207:2384375/4248095 1039:1000238/1939219 16:19676091/22748263 16:1601860/2216112 16:681263/1739539 16:684669/1510001 16:3491336/5154219 16:259364/568894
E idleC16 55549952 832:2711890/4609871 207:2566174/4236078 1039:1013084/1979064
E B16 58294272 832:2733273/4766196 207:2620143/4490105 1039:1010303/1987963 16:1480646/2845317 16:292023/637898 16:266464/591928 16:270761/416372 16:483804/2683402 16:230850/288728
E idleB16 55779328 832:2863543/4812088 207:2745080/4768859 1039:1014363/1943626
E C 58597376 832:2755797/5261548 207:2630145/4923674 1039:997698/1934336 16:20127271/27575092 16:1694531/3345006 16:886615/1989929 16:704509/2011682 16:3556937/6847951 16:300315/776128
E idleC 55898112 832:2807292/4930380 207:2723115/4551865 1039:1024094/1953711
E B 57159680 832:2814786/4630842 207:2661356/4430492 1039:982213/2026238 16:1735804/2513113 16:418816/653291 16:273305/421359 16:273615/464796 16:496384/765101 16:258002/399406
E idleB 55169024 832:2876100/5005855 207:2808870/4245184 1039:1043339/1960509
E round=5
E C 59936768 832:2778564/4816018 207:2587540/4130435 1039:986008/1926317 16:20846577/25835689 16:1538965/2718005 16:826164/1772530 16:822278/1545455 16:3903383/5939444 16:270450/434089
E idleB16 55676928 832:2817244/4610234 207:2758684/4482403 1039:1014005/1977348
E B16 58568704 832:2754430/4527826 207:2627225/4122392 1039:1052568/1953810 16:1580178/2707098 16:287476/444495 16:248097/463864 16:207705/443212 16:464865/651729 16:240374/353557
E idleC16 53981184 832:2921685/4846401 207:2789339/4674388 1039:1008252/1982187
E C16 60059648 832:3116330/5080703 207:3006106/4739877 1039:1039607/1984933 16:23543045/33099379 16:1962148/3000224 16:1033188/1566568 16:825313/1694041 16:4215319/6988147 16:335038/497955
E base 69558272 832:2914647/5018318 207:2732541/4653009 1039:993732/1886754
E repeat 70594560 832:2885061/4666346 207:2833741/4198817 1039:1008981/1970686
E head 70463488 832:2787291/4659929 207:2555469/4522063 1039:1002846/1991637
E idleB 55910400 832:2845778/4807619 207:2757211/4478115 1039:996671/1924959
E B 58556416 832:3108134/5075954 207:3002125/4915859 1039:1007594/1985307 16:2261052/3254050 16:371293/757009 16:299575/458095 16:262719/566700 16:495853/749789 16:280215/448140
E idleC 56004608 832:3257712/5666771 207:3050270/5041099 1039:1014660/1973800
E round=6
E idleC 53526528 832:3141379/5249895 207:3054322/4738239 1039:1003739/1921759
E B 58441728 832:2815502/4890529 207:2682952/4335519 1039:1009298/1980997 16:1792070/2865120 16:351083/548603 16:254897/556104 16:236930/695887 16:454670/607081 16:270581/414088
E idleB 55554048 832:2541088/4345651 207:2392645/3985039 1039:1001156/1915607
E head 71815168 832:2594924/4352798 207:2490030/3818253 1039:1011102/1946459
E repeat 68931584 832:2516625/4177332 207:2418252/4101677 1039:1050896/1986659
E base 70217728 832:2585996/4004333 207:2417116/3618411 1039:1015843/1914741
E C16 60076032 832:2463621/4176437 207:2248762/3653851 1039:1004205/1966122 16:17347580/20573308 16:1343240/2893834 16:714665/1031016 16:708586/1216548 16:3461976/4957577 16:236389/401059
E idleC16 56401920 832:2822816/4647316 207:2799215/4544680 1039:991078/1972504
E B16 56700928 832:2750327/4599758 207:2588410/4290557 1039:983583/1971596 16:1551206/3153299 16:359095/727315 16:285073/531687 16:237220/401380 16:479998/1033619 16:245252/562194
E idleB16 55820288 832:2837697/4726557 207:2757086/4447708 1039:1020851/1981525
E C 59142144 832:2626785/4735309 207:2549783/4654498 1039:999136/1978110 16:19982514/23167701 16:1788596/2341526 16:772793/1424783 16:720815/1907467 16:3758808/6610188 16:257481/671860
E 2026-12-15T23:58:22Z seed=134
E quotas temp=false page=1/100/1000:0+1001=PAGE_SIZE set=1000+1/32768+1=TOO_LARGE principal=3+1/1001+1/32782+1=QUOTA intact cleanup_ms<=82
E skew temp=false owners=3 admitted=3 QUOTA=0 delta_heap_B=101490 cleanup_ms<=78
E skew temp=false owners=1 admitted=3 QUOTA=97 delta_heap_B=101490 cleanup_ms<=70
E fill temp=false MiB=16 attempts=1 ok=1 CAPACITY=0 page100_ns=118610/168066 leases=0 db_B=0 delta_heap_B=82081 rss_B=47796224
E fill temp=false MiB=16 attempts=10 ok=6 CAPACITY=4 page100_ns=130178/165411 leases=0 db_B=0 delta_heap_B=502377 rss_B=47837184
E fill temp=false MiB=16 attempts=100 ok=6 CAPACITY=94 page100_ns=108494/162828 leases=0 db_B=0 delta_heap_B=645943 rss_B=47837184
E release temp=false MiB=16 cleanup_ms<=67 rss_B=40812544/47837184 delta_heap_B=309215 HWM_B=47837184
E fill temp=false MiB=64 attempts=1 ok=1 CAPACITY=0 page100_ns=124849/199212 leases=0 db_B=0 delta_heap_B=84153 rss_B=47730688
E fill temp=false MiB=64 attempts=10 ok=10 CAPACITY=0 page100_ns=147454/219774 leases=0 db_B=0 delta_heap_B=755857 rss_B=47771648
E fill temp=false MiB=64 attempts=100 ok=27 CAPACITY=73 page100_ns=108185/174956 leases=0 db_B=0 delta_heap_B=1959381 rss_B=47771648
E release temp=false MiB=64 cleanup_ms<=77 rss_B=40615936/47771648 delta_heap_B=317967 HWM_B=47771648
E temp=false revoke original/cursor=-32602 cleanup_ms<=73
E temp=false publish original/cursor=-32602 cleanup_ms<=72
E quotas temp=true page=1/100/1000:0+1001=PAGE_SIZE set=1000+1/32768+1=TOO_LARGE principal=3+1/1001+1/32782+1=QUOTA intact cleanup_ms<=72
E skew temp=true owners=3 admitted=3 QUOTA=0 delta_heap_B=13608 cleanup_ms<=70
E skew temp=true owners=1 admitted=3 QUOTA=97 delta_heap_B=30472 cleanup_ms<=67
E fill temp=true MiB=16 attempts=1 ok=1 CAPACITY=0 page100_ns=692212/932547 leases=1 db_B=65536 delta_heap_B=56322 rss_B=47587328
E fill temp=true MiB=16 attempts=10 ok=6 CAPACITY=4 page100_ns=680734/800136 leases=6 db_B=393216 delta_heap_B=336847 rss_B=47640576
E fill temp=true MiB=16 attempts=100 ok=6 CAPACITY=94 page100_ns=689908/859776 leases=6 db_B=393216 delta_heap_B=485021 rss_B=47640576
E release temp=true MiB=16 cleanup_ms<=79 rss_B=38481920/47640576 delta_heap_B=327009 HWM_B=47640576
E fill temp=true MiB=64 attempts=1 ok=1 CAPACITY=0 page100_ns=737100/942983 leases=1 db_B=65536 delta_heap_B=54250 rss_B=47763456
E fill temp=true MiB=64 attempts=10 ok=8 CAPACITY=2 page100_ns=768858/1005748 leases=8 db_B=524288 delta_heap_B=400564 rss_B=47857664
E fill temp=true MiB=64 attempts=100 ok=8 CAPACITY=92 page100_ns=1049555/1341959 leases=8 db_B=524288 delta_heap_B=548658 rss_B=49954816
E release temp=true MiB=64 cleanup_ms<=93 rss_B=38658048/49954816 delta_heap_B=324630 HWM_B=49954816
E temp=true revoke original/cursor=-32602 cleanup_ms<=69
E temp=true publish original/cursor=-32602 cleanup_ms<=90
E threshold unsupported 4097=memory 4098=32xTEMP_UNSUPPORTED heap_B=3298597/3299357 leases=0
E threshold paired 4097=memory 4098=spill heap_B=3302963/3303450 leases=0
E shape false empty 0 2 3291431/269440 34166/93349/32041/336 45236224/47390720/47390720 0/0/77
E shape false one 1 33 2070847/288789 33830/90178/32041/0 47529984/47538176/47538176 0/0/82
E shape false wide 1 32768 2889941/269500 33830/235205/267308/0 49668096/49668096/49668096 0/0/78
E shape false ids 128 2837 1939457/237330 33830/153261/55112/0 49455104/49479680/49479680 0/0/71
E shape false cut 128 4097 2227665/229599 35902/160520/66488/2072 49479680/49491968/49491968 0/0/71
E shape false over 128 4098 1670819/239774 31758/156376/66492/-2072 49491968/49491968/49491968 0/0/64
E shape false max 1000 32768 4893996/584408 33830/683761/269876/0 49491968/51695616/51695616 0/0/72
E shape false tracks 128 9793 2080651/293566 33830/168729/101944/0 49819648/51408896/49852416 0/0/70
E shape false albums 50 3980 2784070/364845 33868/122188/66058/0 49852416/51408896/49852416 0/0/71
E shape false nested 10 908 2625649/322109 31796/102800/44266/-2072 49860608/51408896/49860608 0/0/67
E shape true empty 0 2 4700282/211441 1400/60583/32041/336 45084672/47243264/47243264 0/0/77
E shape true one 1 33 8912052/1119671 4536/67510/32041/0 47398912/47423488/47423488 1/32768/72
E shape true wide 1 32768 9651485/3157567 4536/206574/267508/0 49561600/51658752/51658752 1/32768/73
E shape true ids 128 2837 19012549/1637989 5848/147169/55312/0 51154944/51580928/51179520 1/32768/70
E shape true cut 128 4097 21735346/1655565 5848/152047/66688/0 51208192/51580928/51286016 1/65536/71
E shape true over 128 4098 20098338/1683808 5848/152047/66692/0 51286016/51580928/51343360 1/65536/76
E shape true max 1000 32768 110774947/4694703 5848/677360/268004/-2072 51093504/53219328/53219328 1/147456/87
E shape true tracks 128 9793 23981269/1925696 7920/162848/102144/2072 53219328/53231616/53231616 1/65536/86
E shape true albums 50 3980 15283173/1802322 3814/109003/66258/-2072 53235712/53235712/53235712 1/32768/75
E shape true nested 10 908 13433723/1392901 4574/82371/44466/0 53235712/53235712/53235712 1/32768/88
E renew prepare+signal n=200 77227/151209 cleanup_ms<=169
E file temp=false n=100 graphql=696095/995429 page=206193/377221
E audit temp=false n=100 graphql=1661551/4870884 page=1155168/1769893
E file temp=true n=100 graphql=602065/785498 page=774522/1217510
E audit temp=true n=100 graphql=1826066/2597073 page=1929500/3558964
E temp=false +899/+899=renew +900=-32602 cleanup_ms<=80
E temp=true +899/+899=renew +900=-32602 cleanup_ms<=73
E connector leases=2+1 CAPACITY intact cleanup_ms<=87
E connector rows=128+1 CAPACITY intact cleanup_ms<=68
E connector bytes=4097+1 CAPACITY intact cleanup_ms<=75
E connector total_rows=256+1 CAPACITY intact cleanup_ms<=80
E connector total_bytes=8194+1 CAPACITY intact cleanup_ms<=73
E connector TTL=3 renewed=3 expired=-32602 cleanup_ms<=73
E 2026-12-15T23:58:51Z seed=134
E H1 zero 0 single 1000 848193/1540924 leases=0
E H1 zero 0 500 1483 3027390/5578341 0 1948281 239177728
E H1 zero 0 5000 12322 74630262/101212925 2778 1888193 362283008
E H1 zero 0 7500 11576 81632748/104789085 11015 2857033 438968320
E H1 zero 0 10000 11266 83546076/116486481 18905 18099386 502996992
E H1 zero 0 2500 7604 3148229/8056775 0 1754716 369254400
E H1 zero 0 rss/heap/peak/tcp 47366144/4226831/4331198/638976 HWM=507310080
E H1 zero 0 rss/heap/peak/tcp 380076032/149418841/321794074/0 HWM=507310080
E H1 zero 0 rss/heap/peak/tcp 342654976/156654657/479852519/0 HWM=507310080
E H1 B 27 single 1000 1308845/2438983 leases=0
E H1 B 27 500 1483 2843299/4801971 0 1981132 241766400
E H1 B 27 5000 13560 67727073/86275042 1540 1593140 366874624
E H1 B 27 7500 13637 71171892/91302790 8954 3311256 445792256
E H1 B 27 10000 13723 70556866/94443215 16448 6417066 487133184
E H1 B 27 2500 7604 2861652/6102012 0 1774313 364195840
E H1 B 27 rss/heap/peak/tcp 51159040/5205812/6079787/1744896 HWM=488992768
E H1 B 27 rss/heap/peak/tcp 379256832/150292448/323113360/0 HWM=488992768
E H1 B 27 rss/heap/peak/tcp 328757248/157176446/480955005/0 HWM=488992768
E H1 C 8 single 1000 1116162/2061618 leases=8
E H1 C 8 500 1483 2634430/4388058 0 1969176 240472064
E H1 C 8 5000 13892 66394180/84584621 1208 1563034 360407040
E H1 C 8 7500 13471 72402553/90197895 9120 3012720 439578624
E H1 C 8 10000 12522 75481975/99527522 17649 15278123 502390784
E H1 C 8 2500 7604 3299901/8522845 0 1804606 367439872
E H1 C 8 rss/heap/peak/tcp 51011584/4295408/4493807/0 HWM=505913344
E H1 C 8 rss/heap/peak/tcp 389251072/149424683/329997600/0 HWM=505913344
E H1 C 8 rss/heap/peak/tcp 335441920/156486901/479968727/741376 HWM=505913344
E H2 C 8 single 1000 1218349/2225020 leases=8
E H2 C 8 500 1483 2582243/4250648 0 1933970 2034356224
E H2 C 8 5000 15100 32084696/58379269 0 1606031 2059841536
E H2 C 8 7500 15323 63269204/78682202 7268 1825762 2072305664
E H2 C 8 10000 14862 63955425/86947450 15309 11023746 2075594752
E H2 C 8 2500 7604 2899067/5518565 0 1768107 2066149376
E H2 C 8 rss/heap/peak/tcp 49143808/4293496/4508459/745472 HWM=2078466048
E H2 C 8 rss/heap/peak/tcp 2032807936/1969833506/1970543070/0 HWM=2078466048
E H2 C 8 rss/heap/peak/tcp 2066149376/1984269717/2001647934/712704 HWM=2078466048
E H2 B 27 single 1000 1159016/2432725 leases=0
E H2 B 27 500 1483 2970022/5227998 0 1890655 2095030272
E H2 B 27 5000 13590 67208555/88263337 1510 2432979 2129629184
E H2 B 27 7500 13938 68505215/89342557 8653 18778614 2130800640
E H2 B 27 10000 13193 66298884/94052412 16978 25428962 2134269952
E H2 B 27 2500 7604 3417439/7484296 0 1712424 2125991936
E H2 B 27 rss/heap/peak/tcp 50819072/5201964/6092503/0 HWM=2135650304
E H2 B 27 rss/heap/peak/tcp 2093236224/1970681965/1971398035/0 HWM=2135650304
E H2 B 27 rss/heap/peak/tcp 2125991936/1985235796/2001298646/0 HWM=2135650304
E H2 zero 0 single 1000 1300734/2299042 leases=0
E H2 zero 0 500 1483 2972823/5026324 0 1948497 2092584960
E H2 zero 0 5000 12848 70363606/101672824 2252 1665095 2125451264
E H2 zero 0 7500 12996 72262359/93764300 9595 5852093 2127003648
E H2 zero 0 10000 12022 73020280/107821763 18149 16518418 2131685376
E H2 zero 0 2500 7604 3130240/6947963 0 1745257 2123362304
E H2 zero 0 rss/heap/peak/tcp 48693248/4226818/4347749/0 HWM=2134450176
E H2 zero 0 rss/heap/peak/tcp 2093047808/1969614228/1970182200/700416 HWM=2134450176
E H2 zero 0 rss/heap/peak/tcp 2123362304/1983966342/2000806155/692224 HWM=2134450176
E 2026-12-16T00:07:10Z seed=134
E boundary=quotaB round=1
E idle-quotaB 54079488 430:3026150/6262372 107:2917564/6708458
E quotaB 58273792 430:2917386/5539523 107:2876691/5341648
E boundary=quotaB round=2
E quotaB 58548224 430:3006621/5648124 107:2845205/5910994
E idle-quotaB 54030336 430:2904647/5822981 107:2866044/5152282
E boundary=quotaB round=3
E idle-quotaB 54308864 430:2650795/5225651 107:2557450/5539313
E quotaB 58388480 430:2614547/4833163 107:2471600/4518874
E boundary=quotaB round=4
E quotaB 58515456 430:2553483/4844459 107:2418221/4601095
E idle-quotaB 53903360 430:2577716/5257792 107:2361611/5366532
E boundary=quotaC round=1
E idle-quotaC 53850112 430:2616368/4657911 107:2645538/4364856
E quotaC 60252160 430:2725261/4594915 107:2599144/6038541
E boundary=quotaC round=2
E quotaC 60477440 430:2555430/4651581 107:2382247/5144805
E idle-quotaC 54042624 430:2636740/4987602 107:2586245/5169078
E boundary=quotaC round=3
E idle-quotaC 54292480 430:2675737/4841194 107:2498267/5588919
E quotaC 60522496 430:2690373/5627360 107:2670716/5501645
E boundary=quotaC round=4
E quotaC 60559360 430:2668089/4848844 107:2618574/4935420
E idle-quotaC 54001664 430:2919449/5389077 107:2773807/6603349
E boundary=unpaired round=1
E idle-unpaired 54181888 430:2722717/5025759 107:2681855/4441465
E unpaired 54558720 430:2851902/5407645 107:2800522/6042816
E boundary=unpaired round=2
E unpaired 53960704 430:2751485/4712666 107:2636924/4599982
E idle-unpaired 53911552 430:2787609/5667998 107:2723179/6097281
E boundary=unpaired round=3
E idle-unpaired 53870592 430:2768939/5013605 107:2692633/5229558
E unpaired 54247424 430:2748891/5536138 107:2700683/5685215
E boundary=unpaired round=4
E unpaired 54149120 430:2763108/4841361 107:2697232/4739641
E idle-unpaired 53862400 430:2666669/4569715 107:2576253/5640625
E boundary=nodeB round=1
E idle-nodeB 54157312 430:2781416/5275919 107:2600393/5344525
E nodeB 54095872 430:2615894/4809043 107:2674384/4301162
E boundary=nodeB round=2
E nodeB 54272000 430:2699262/4548533 107:2697801/5435244
E idle-nodeB 54128640 430:2796086/4834530 107:2697123/6175127
E boundary=nodeB round=3
E idle-nodeB 54059008 430:2821977/6049547 107:2653279/6200905
E nodeB 54439936 430:2782306/5112971 107:2714434/5180542
E boundary=nodeB round=4
E nodeB 54493184 430:2737460/5585277 107:2749666/4952387
E idle-nodeB 53915648 430:2726800/5010525 107:2727574/4442257
E boundary=nodeC round=1
E idle-nodeC 53796864 430:2739769/5247626 107:2712331/5422341
E nodeC 56393728 430:2763844/5297685 107:2722364/5887538
E boundary=nodeC round=2
E nodeC 55046144 430:2867876/5382569 107:2634296/6087077
E idle-nodeC 54091776 430:2710406/4859466 107:2649094/4231571
E boundary=nodeC round=3
E idle-nodeC 54157312 430:2878617/5141040 107:2555276/4998627
E nodeC 56360960 430:2737073/5571432 107:2406766/5416675
E boundary=nodeC round=4
E nodeC 54128640 430:2687869/4797085 107:2558140/5695280
E idle-nodeC 53895168 430:2826429/5055997 107:2662649/5138813
E boundary=engineLeases round=1
E idle-engineLeases 54362112 430:2573094/4479178 107:2513405/4568003
E engineLeases 54210560 430:2694847/4953344 107:2618426/6499955
E boundary=engineLeases round=2
E engineLeases 56512512 430:2588572/4887206 107:2553968/4889128
E idle-engineLeases 54185984 430:2829679/4708713 107:2781553/4116436
E boundary=engineLeases round=3
E idle-engineLeases 53850112 430:2720498/4329154 107:2566565/3849421
E engineLeases 56373248 430:2580230/4378965 107:2453652/5090682
E boundary=engineLeases round=4
E engineLeases 56283136 430:2612948/4919705 107:2494282/5375486
E idle-engineLeases 54378496 430:2742944/4570924 107:2642544/4606110
E boundary=leases round=1
E idle-leases 53825536 430:2950666/5168628 107:2817011/4598380
E leases 54317056 430:2664560/4740334 107:2542412/4138335
E boundary=leases round=2
E leases 54288384 430:2762413/4283830 107:2614543/4188896
E idle-leases 54038528 430:2674959/4760286 107:2615395/4072297
E boundary=leases round=3
E idle-leases 53911552 430:2626324/4281915 107:2534463/4156495
E leases 54267904 430:2818157/4746721 107:2719129/4912975
E boundary=leases round=4
E leases 54427648 430:2774211/4524172 107:2720809/4874857
E idle-leases 53989376 430:2836420/5545781 107:2596934/5061401
E boundary=rows round=1
E idle-rows 54251520 430:2963643/5065046 107:2818280/4365860
E rows 55320576 430:3099866/4960156 107:2933922/4318741
E boundary=rows round=2
E rows 56303616 430:3218154/5726777 107:3060639/5138355
E idle-rows 53968896 430:3304612/5595704 107:3168722/4899355
E boundary=rows round=3
E idle-rows 54366208 430:3189277/5419352 107:3070987/5012187
E rows 56291328 430:2899134/4939809 107:2741548/4570946
E boundary=rows round=4
E rows 56823808 430:2905485/4868336 107:2849804/4632585
E idle-rows 53891072 430:2938089/4667275 107:2884576/4628592
E boundary=bytes round=1
E idle-bytes 54095872 430:3241607/5943823 107:3070473/5117676
E bytes 54329344 430:2834942/4926313 107:2603981/4731837
E boundary=bytes round=2
E bytes 54194176 430:2593077/4166045 107:2417642/3805174
E idle-bytes 54095872 430:2541767/4523615 107:2456788/4433624
E boundary=bytes round=3
E idle-bytes 53940224 430:2532270/4184593 107:2479391/3603049
E bytes 56365056 430:2590637/4388630 107:2429082/4494511
E boundary=bytes round=4
E bytes 54566912 430:2608085/4822026 107:2578111/4033897
E idle-bytes 53792768 430:2666015/4615055 107:2592996/4393792
E boundary=total_rows round=1
E idle-total_rows 54251520 430:2630285/4630661 107:2491974/4483768
E total_rows 56262656 430:2742755/4670036 107:2606138/4047872
E boundary=total_rows round=2
E total_rows 56561664 430:2572730/4751010 107:2495369/4168641
E idle-total_rows 54218752 430:2778124/4855192 107:2528974/4434297
E boundary=total_rows round=3
E idle-total_rows 54165504 430:2923215/4892533 107:2781344/4584590
E total_rows 56053760 430:2975977/5329729 107:2836591/5308966
E boundary=total_rows round=4
E total_rows 56246272 430:3036703/5184097 107:2994128/5286601
E idle-total_rows 54112256 430:2779829/4729954 107:2535849/4362949
E boundary=total_bytes round=1
E idle-total_bytes 53985280 430:2937340/4638272 107:2818758/4152027
E total_bytes 54468608 430:2892721/5265558 107:2629486/4424947
E boundary=total_bytes round=2
E total_bytes 54607872 430:2677946/4682118 107:2630400/4155720
E idle-total_bytes 55775232 430:2961895/4974803 107:2823065/4697745
E boundary=total_bytes round=3
E idle-total_bytes 53985280 430:3201190/5470501 107:2995991/5385924
E total_bytes 55185408 430:2885212/5678823 107:2693446/4736885
E boundary=total_bytes round=4
E total_bytes 56524800 430:2769428/4992359 107:2694205/5133284
E idle-total_bytes 54083584 430:2770789/4686439 107:2586471/4509194
E boundary=expiry round=1
E idle-expiry 56926208 1616:2966275/5080286 403:2843671/5065555
E expiry 57475072 1616:3239886/5483870 403:3091232/5314187
E boundary=expiry round=2
E expiry 57864192 1616:3012099/5332618 403:2905182/4844881
E idle-expiry 58228736 1616:2933204/4896359 403:2888140/4755330
E boundary=expiry round=3
E idle-expiry 57704448 1616:3234104/5786843 403:3165723/5300704
E expiry 57794560 1616:3199835/5393005 403:3064639/5366066
E boundary=expiry round=4
E expiry 58028032 1616:3222137/5463074 403:3082893/5113924
E idle-expiry 56983552 1616:2754430/4864730 403:2645388/4629118
```
