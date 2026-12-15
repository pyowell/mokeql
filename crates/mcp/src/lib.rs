//! MokeQL's MCP frontend for HTTP and stdio: one deep module
//! (`docs/adr/0016-crates-mcp-shape.md`).
//!
//! - [`Catalog::new`], built at startup beside the JSON:API catalog: per role, the
//!   `server/discover`, `tools/list`, `resources/list` and
//!   `resources/templates/list` results as prebuilt bytes, and the compiled
//!   per-model tools (which models, fields, relationships and functions a role
//!   sees: `visibility.rs`; their tables: `tools.rs`; their JSON Schemas:
//!   `schema.rs`; the decoder of their arguments, with the guardrails:
//!   `decode.rs`), and the context resources, `mokeql://schema` and one
//!   `mokeql://model/{name}` card per model the role sees (`cards.rs`). A role
//!   past `compact_threshold` (or with `ToolMode::Compact`) gets compact mode's
//!   tools instead: `list_models`, `describe_model`, `query` over an OpenDD
//!   `QueryRequest` and `call_command` (`compact.rs`; their decoders and the
//!   guardrail walk of `query`: `decode_compact.rs`).
//! - [`check_origin`], run before authentication: a present, invalid `Origin` is `403`.
//! - [`handle`], which answers one POST for an already resolved session: the MCP
//!   2026-07-28 header and `_meta` checks, JSON-RPC, and the reply.
//! - [`handle_stdio`], which answers a single JSON-RPC line for a local session.
//! - [`middleware_error_response`], which shapes the auth layers' errors.
//!
//! Behind them, `handle` checks HTTP things and calls the private `dispatch`, which
//! knows only JSON-RPC. Both adapters share dispatch and tool execution.
//!
//! The request path, in order (ADR 0016; the engine's route file does 1 to 3):
//!
//! 0. Admission control, in the engine before the route (ADR 0020, section 7):
//!    `503` with [`OVERLOADED`] (`-32001`, [`overloaded_response`]) when the
//!    node sheds the request.
//! 1. `POST /mcp`; GET and DELETE get `405`. The body is capped at
//!    `--request-body-limit`.
//! 2. `Origin` (`403`).
//! 3. Authentication and session resolution.
//! 4. `MCP-Protocol-Version` and `Mcp-Method` present (`400`, `-32020`); the version
//!    supported (`400`, `-32022`, with `data.supported` and `data.requested`).
//! 5. The body: `-32700` on bad JSON, `-32600` on a batch, a `null` id or a missing
//!    `jsonrpc` (`400` for both). `params._meta` carries
//!    `io.modelcontextprotocol/protocolVersion` and
//!    `io.modelcontextprotocol/clientCapabilities` (`400`, `-32602`), the version
//!    equal to the header; the body's `method`, and `params.name` or `params.uri`,
//!    equal to `Mcp-Method` and `Mcp-Name` (`400`, `-32020`).
//! 6. A notification (no id): `202`, no body.
//! 7. Dispatch: the prebuilt bytes; a `cursor` is `-32602`; an unknown method,
//!    `ping` and `subscriptions/listen` included, is `404` with `-32601`.
//!    `resources/read` of a URI the role has no resource for is `-32602`.
//!    `tools/call` of a listed tool is read in the one pass of step 5 (span
//!    `decode`), its call taken from the decoded-call cache or decoded
//!    (`decoded_calls.rs`), planned (`plan`), executed (`execute`) and written straight from the
//!    connector's rows (`write`), `call.rs`; any refusal from its decode on is an
//!    `isError` result at `200`. An unknown tool is `-32602`.
//! 8. `200`, `application/json`, an exact `Content-Length`.
//!
//! Dual-era (#94, #106): a request whose `Mcp-Method` is `initialize`, whose
//! `MCP-Protocol-Version` is 2025-11-25, or that has no `Mcp-Method` header and
//! no 2026-07-28 `MCP-Protocol-Version`, is a 2025-11-25
//! request, answered statelessly from the same catalog (`handle/legacy.rs`):
//! no session id, the lists without `resultType`, `ttlMs` and `cacheScope`, and
//! a tool result whose `structuredContent` is also one text block. A 2026-07-28
//! request pays only that test.

mod call;
mod cards;
mod catalog;
mod compact;
mod decode;
mod decoded_calls;
mod handle;
mod jsonrpc;
mod names;
mod origin;
#[cfg(feature = "private-preview")]
mod preview;
mod schema;
mod settings;
mod tools;
mod visibility;

pub use call::cache::Runtime as ResultCache;
pub use catalog::{Catalog, Warning};
pub use decode::{DecodedCall, ToolError};
#[doc(hidden)]
pub use decoded_calls::{decoded_call_entries, decoded_call_weight};
pub use handle::stdio::{handle_stdio, handle_stdio_line};
pub use handle::working_sets;
pub use handle::{
    EngineContext, ToolsCallRead, handle, middleware_error_response, overloaded_response,
};
pub use jsonrpc::OVERLOADED;
pub use mokeql_cache::Policy as ResultPolicy;
pub use origin::{OriginPolicy, check_origin};
pub use settings::{McpSettings, ToolMode, WorkingSets, WriteGrant};
