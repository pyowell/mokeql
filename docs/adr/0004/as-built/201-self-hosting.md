# As built: v3 overview and self-hosting guide

Under [ADR 0004](../../0004-rebrand-in-two-phases-keeping-apache-attribution.md)
for [#201](https://github.com/pyowell/mokeql/issues/201).

The [README](../../../../README.md) describes the APIs available today and
keeps the license and attribution intact. It and the contributor guide link
to the [self-hosting guide](../../../self-hosting.md).

The Postgres walkthrough uses the [Chinook workload](../../../../crates/latency-harness/workloads/chinook.json)
so readers can check the same model through GraphQL and MCP. The server
options come from `ServerOptions` and its flattened `AdmissionSettings`.
The guide distinguishes those options from MCP catalog defaults, which
the engine sets in process.
