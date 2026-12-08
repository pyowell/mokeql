# As built: the request envelope and a tool call's arguments read in one pass

Under [ADR 0016: the shape of crates/mcp](../../0016-crates-mcp-shape.md). Ticket [#127](https://github.com/pyowell/mokeql/issues/127). The ticket bumps serde_json to 1.0.157 for RUSTSEC-2026-0649/-0650 (the dependency triage is in [As built: the December 2026 cargo-audit triage](../../0002/as-built/127-cargo-audit-triage.md)). From 1.0.157, serde_json parses every borrowed `RawValue` a second time to validate it, and the MCP layer read most of a request through `RawValue`s.

## What changed

- **Generic envelope (`jsonrpc.rs`).** `params` and `_meta` are read in the same pass as the envelope, by visitors that take any JSON type: a member the checks read that has the wrong type, or is given twice, makes `params` `Invalid`, and a `params` that is not an object makes it `NotObject`. Neither refuses the body. Both are still answered after the envelope, method and header checks, with `-32602` and the request's id, and a notification is still accepted whatever its `params` hold. `cursor` and `clientCapabilities` are now booleans, because the checks only ask whether a cursor was sent and whether the capabilities are an object. Only `id` stays a `RawValue`, because the reply echoes it byte for byte. A tool call's `arguments` is also kept raw, for the fallback path.
- **`tools/call` one pass (`call.rs`, #148's).** `arguments` is read once with `IgnoredAny`. Its bytes, the decoded-call cache's key, are found in the request text. serde borrows a string with no escape straight from the text, so the `"arguments"` key gives the start: past its `"`, the `:` and any whitespace. The next member's key, or the end of the text, gives the end: only whitespace, `,` and `}` can stand between a value and what follows it, so the step back reads a few bytes, never the value. A key written with an escape falls back to the generic path, uncached. The cache decode now runs after the whole body has parsed, so a body that turns out to be malformed leaves no cache entry. The key is still the arguments' bytes as received.
- **`handle.rs`.** It follows the new types. The generic path's `tools/call` fallback takes `arguments` from the same pass instead of parsing `params` again.

One edge case changed: a non-empty array as `_meta` (such as `["2026-07-28", {}]`) used to be accepted by position, as serde's derived decoders read arrays positionally. It is now refused with `-32602`, like an empty one.

## Measured

`cargo xtask bench-gate` against main (8b7635dd): main has serde_json 1.0.150, the head has 1.0.157 and this change.

| Bench | main | head |
| --- | --- | --- |
| `iai_mcp_tools_list` | 9,171 | 7,920 (−13.6%) |
| `iai_mcp_decode` read_call hit | 9,961 | 10,222 (+2.6%) |
| `iai_mcp_decode` read_call miss | 31,352 | 31,611 (+0.8%) |
| `iai_mcp_decode` read_call uncached | 29,326 | 29,507 (+0.6%) |
| `iai_mcp_decode` decode albums_artist_50 | 20,292 | 20,205 (−0.4%) |

Without the change, serde_json 1.0.157 alone put `tools_list` at +26.4% and read_call hit at +31.3%.

Tests: `request_path.rs` pins the error answers above. `decoded_calls_tests.rs` pins the cache key for every position the arguments can take in the body.

**Decision (technical, an agent's, Paul can overrule):** finding the arguments' bytes from the borrowed keys around them, rather than through serde_json's private raw-value protocol, which Paul ruled out.
