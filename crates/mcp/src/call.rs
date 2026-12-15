//! `tools/call` (ADR 0016, "One pass over the body", "How each tool maps to
//! `QueryRequest`" and "Writing the result: one pass from `RowSet`"): the body
//! decoded once with the tool's seed, then planned, executed and written.
//!
//! - [`decode_body`] reads the whole JSON-RPC body once, keeping
//!   `params.arguments` as raw bytes, then gets their call from the role's
//!   decoded-call cache (`decoded_calls.rs`): a hit skips the decode, a miss
//!   decodes them with the decoder of the tool `Mcp-Name` names. When the
//!   read fails (a malformed envelope or malformed arguments), the generic
//!   path of `handle.rs` reads the body again, so every protocol error is the
//!   one any other method gets. Only malformed requests pay for the second
//!   read. Arguments the tool refuses are an `isError` result either way.
//! - [`call_tool`] plans the decoded `QueryRequest` with
//!   `plan::plan_query_request`, runs each entry of `ExecutionPlan::Queries`
//!   with `execute::resolve_ndc_query_execution` (concurrently when there are
//!   several), with the engine's plugin configs, and writes the JSON-RPC
//!   reply around `rowset_writer::write_response_to` in one buffer. Each step has its own
//!   span under the route's `mcp` span: `plan`, `execute` and `write` (and
//!   `decode`, opened by `handle`).
//! - Every refusal from the decode on (arguments, guardrails, planning,
//!   permissions included, execution and writing) is a `CallToolResult` with
//!   `isError: true` and one text block, at `200`. Internal details follow
//!   `ExposeInternalErrors`.

use std::borrow::Cow;
use std::fmt;
use std::sync::Arc;

use hasura_authn_core::Session;
use http::{HeaderMap, header::AUTHORIZATION};
use open_dds::query::{Alias, QueryRequest};
use plan_types::{NDCQueryExecution, ProcessResponseAs, QueryExecutionTree};
use rowset_writer::{Cardinality, RawResponse, RootShape, WriteError};
use serde::de::{self, DeserializeSeed, IgnoredAny, MapAccess, Visitor};
use serde_json::value::RawValue;
use tracing_util::{ErrorVisibility, SpanVisibility, TraceableError};

use crate::decode::{Decoded, QUERY_ALIAS, QueryOutput, ToolError};
use crate::decoded_calls::DecodedCalls;
use crate::handle::{EngineContext, MCP_METHOD, MCP_NAME, MCP_PROTOCOL_VERSION};
use crate::jsonrpc::{Era, Meta, StrSeed, result_head};
use crate::tools::CompiledTool;

pub(crate) mod cache;
pub(crate) mod snapshot;

/// `tools/call`'s body, read in one pass.
pub(crate) struct CallBody<'a> {
    pub jsonrpc: Option<Cow<'a, str>>,
    /// `Some` whenever the member is present, `null` included.
    pub id: Option<&'a RawValue>,
    pub method: Option<Cow<'a, str>>,
    pub params: Option<CallParams<'a>>,
}

/// `tools/call`'s `params`, with its arguments already decoded.
pub(crate) struct CallParams<'a> {
    pub meta: Option<Meta<'a>>,
    pub name: Option<Cow<'a, str>>,
    pub cursor: Option<&'a RawValue>,
    pub uri: Option<Cow<'a, str>>,
    pub call: Result<Arc<Decoded>, ToolError>,
}

/// The tool a body is read for: the tool, its index in the role's tools,
/// and the role's decoded-call cache.
#[derive(Clone, Copy)]
pub(crate) struct CallTool<'t> {
    pub tool: &'t CompiledTool,
    pub index: usize,
    pub calls: &'t DecodedCalls,
}

/// Reads a `tools/call` body once, then gets the call of its
/// `params.arguments` for `tool` from the cache, or decodes it. `None` when
/// the body is not a well-formed request of that shape: the caller then
/// takes the generic path.
///
/// The body is checked as UTF-8 once, up front, and then read as a `str`:
/// read as bytes, each string would be checked again as it is read. The
/// arguments are read once, skipped as any JSON value; their bytes, the
/// cache's key, are then found in the text, between the `:` after their key
/// and the member, or the end, that follows them (`Span`).
pub(crate) fn decode_body<'a>(body: &'a [u8], tool: CallTool<'_>) -> Option<CallBody<'a>> {
    let text = std::str::from_utf8(body).ok()?;
    let mut deserializer = serde_json::Deserializer::from_str(text);
    let read = BodySeed(text).deserialize(&mut deserializer).ok()?;
    deserializer.end().ok()?;
    read.finish(text, tool)
}

/// The body as the one pass reads it, before the arguments' call.
struct BodyRead<'a> {
    jsonrpc: Option<Cow<'a, str>>,
    id: Option<&'a RawValue>,
    method: Option<Cow<'a, str>>,
    params: Option<CallParamsRead<'a>>,
    /// Where `params` ends: before the member of the body that follows it.
    after_params: Boundary,
}

/// `params` as the one pass reads them, before the arguments' call.
struct CallParamsRead<'a> {
    meta: Option<Meta<'a>>,
    name: Option<Cow<'a, str>>,
    cursor: Option<&'a RawValue>,
    uri: Option<Cow<'a, str>>,
    arguments: Span,
}

/// Where the arguments are in the text.
#[derive(Clone, Copy)]
enum Span {
    Missing,
    /// From `start`; `end` is `None` while they are the last member of
    /// `params`, whose end the body's next member tells.
    At {
        start: usize,
        end: Option<usize>,
    },
    /// Not found in the text (a key written with an escape): the generic
    /// path reads the body.
    Unknown,
}

/// What follows a value: the next member's key, at the offset of its `"`,
/// or the end of the text.
#[derive(Clone, Copy)]
enum Boundary {
    Key(usize),
    End,
    Unknown,
}

impl<'a> BodyRead<'a> {
    /// The arguments' bytes, and their call from the cache or decoded.
    fn finish(self, text: &'a str, tool: CallTool<'_>) -> Option<CallBody<'a>> {
        let params = match self.params {
            None => None,
            Some(params) => {
                let arguments = match params.arguments {
                    Span::Missing => "null",
                    Span::Unknown => return None,
                    Span::At { start, end } => {
                        let end = match (end, self.after_params) {
                            (Some(end), _) => end,
                            // The arguments, then `params`' `}`.
                            (None, Boundary::Key(at)) => value_end(text, at, true, 1)?,
                            (None, Boundary::End) => value_end(text, text.len(), false, 2)?,
                            (None, Boundary::Unknown) => return None,
                        };
                        text.get(start..end)?
                    }
                };
                // Missing or `null` arguments are `{}`, as on the generic path.
                let arguments = if arguments == "null" { "{}" } else { arguments };
                Some(CallParams {
                    meta: params.meta,
                    name: params.name,
                    cursor: params.cursor,
                    uri: params.uri,
                    // The arguments' bytes as received: the cache's key.
                    call: tool
                        .calls
                        .decode(tool.index, tool.tool, arguments.as_bytes()),
                })
            }
        };
        Some(CallBody {
            jsonrpc: self.jsonrpc,
            id: self.id,
            method: self.method,
            params,
        })
    }
}

/// The offset in `text` of `part`, when `part` is a slice of it (a string
/// read with no escape is: the deserializer borrows it from the text).
fn offset(text: &str, part: &str) -> Option<usize> {
    let start = part.as_ptr().addr().checked_sub(text.as_ptr().addr())?;
    (start + part.len() <= text.len()).then_some(start)
}

fn is_whitespace(byte: u8) -> bool {
    matches!(byte, b' ' | b'\n' | b'\t' | b'\r')
}

/// The offset of the `"` that opens `key`, a key just read.
fn key_quote(text: &str, key: &Cow<'_, str>) -> Option<usize> {
    let Cow::Borrowed(key) = key else {
        return None;
    };
    let at = offset(text, key)?.checked_sub(1)?;
    (text.as_bytes()[at] == b'"').then_some(at)
}

/// Where the value of `key`, a key just read, starts: past its closing `"`,
/// the `:` and any whitespace.
fn value_start(text: &str, key: &Cow<'_, str>) -> Option<usize> {
    let Cow::Borrowed(key) = key else {
        return None;
    };
    let bytes = text.as_bytes();
    let mut at = offset(text, key)? + key.len();
    if bytes.get(at) != Some(&b'"') {
        return None;
    }
    at += 1;
    while bytes.get(at).copied().is_some_and(is_whitespace) {
        at += 1;
    }
    if bytes.get(at) != Some(&b':') {
        return None;
    }
    at += 1;
    while bytes.get(at).copied().is_some_and(is_whitespace) {
        at += 1;
    }
    Some(at)
}

/// Where a value ends that `at` (a key's `"`, or the end of the text) follows,
/// after `comma` (one `,` before `at`) and `braces` closing `}`. Only
/// whitespace, `,` and `}` can stand between a value and what follows it, so
/// the step back reads a few bytes, never the value.
fn value_end(text: &str, at: usize, comma: bool, braces: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut at = at;
    let skip = |at: &mut usize| {
        while *at > 0 && is_whitespace(bytes[*at - 1]) {
            *at -= 1;
        }
    };
    let expect = |at: &mut usize, byte: u8| -> Option<()> {
        (*at > 0 && bytes[*at - 1] == byte).then(|| *at -= 1)
    };
    skip(&mut at);
    if comma {
        expect(&mut at, b',')?;
        skip(&mut at);
    }
    for _ in 0..braces {
        expect(&mut at, b'}')?;
        skip(&mut at);
    }
    Some(at)
}

struct BodySeed<'t>(&'t str);

impl<'de> DeserializeSeed<'de> for BodySeed<'_> {
    type Value = BodyRead<'de>;
    fn deserialize<D: de::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_map(self)
    }
}

impl<'de> Visitor<'de> for BodySeed<'_> {
    type Value = BodyRead<'de>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a JSON-RPC request")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut body = BodyRead {
            jsonrpc: None,
            id: None,
            method: None,
            params: None,
            after_params: Boundary::End,
        };
        let mut params_open = false;
        while let Some(key) = map.next_key_seed(StrSeed)? {
            if std::mem::take(&mut params_open) {
                body.after_params =
                    key_quote(self.0, &key).map_or(Boundary::Unknown, Boundary::Key);
            }
            match &*key {
                "jsonrpc" => once(&mut body.jsonrpc, map.next_value_seed(StrSeed)?)?,
                "id" => once(&mut body.id, map.next_value::<&'de RawValue>()?)?,
                "method" => once(&mut body.method, map.next_value_seed(StrSeed)?)?,
                "params" => {
                    once(&mut body.params, map.next_value_seed(ParamsSeed(self.0))?)?;
                    params_open = true;
                }
                _ => {
                    map.next_value::<IgnoredAny>()?;
                }
            }
        }
        Ok(body)
    }
}

struct ParamsSeed<'t>(&'t str);

impl<'de> DeserializeSeed<'de> for ParamsSeed<'_> {
    type Value = CallParamsRead<'de>;
    fn deserialize<D: de::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_map(self)
    }
}

impl<'de> Visitor<'de> for ParamsSeed<'_> {
    type Value = CallParamsRead<'de>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the params of tools/call")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let text = self.0;
        let mut meta = None;
        let mut name = None;
        let mut cursor = None;
        let mut uri = None;
        let mut arguments = Span::Missing;
        let mut arguments_open = false;
        while let Some(key) = map.next_key_seed(StrSeed)? {
            if std::mem::take(&mut arguments_open) {
                arguments = match (arguments, key_quote(text, &key)) {
                    (Span::At { start, .. }, Some(at)) => match value_end(text, at, true, 0) {
                        Some(end) => Span::At {
                            start,
                            end: Some(end),
                        },
                        None => Span::Unknown,
                    },
                    _ => Span::Unknown,
                };
            }
            match &*key {
                "_meta" => once(&mut meta, map.next_value::<Option<Meta<'de>>>()?)?,
                "name" => once(&mut name, map.next_value_seed(StrSeed)?)?,
                "cursor" => once(&mut cursor, map.next_value::<Option<&'de RawValue>>()?)?,
                "uri" => once(&mut uri, map.next_value_seed(StrSeed)?)?,
                "arguments" => {
                    if !matches!(arguments, Span::Missing) {
                        return Err(de::Error::custom("a member is given twice"));
                    }
                    arguments = match value_start(text, &key) {
                        Some(start) => {
                            arguments_open = true;
                            Span::At { start, end: None }
                        }
                        None => Span::Unknown,
                    };
                    map.next_value::<IgnoredAny>()?;
                }
                _ => {
                    map.next_value::<IgnoredAny>()?;
                }
            }
        }
        Ok(CallParamsRead {
            meta: meta.flatten(),
            name,
            cursor: cursor.flatten(),
            uri,
            arguments,
        })
    }
}

/// Sets a member read once; a second one is refused, as the generic path's
/// derived decoders refuse it.
fn once<T, E: de::Error>(slot: &mut Option<T>, value: T) -> Result<(), E> {
    if slot.is_some() {
        return Err(E::custom("a member is given twice"));
    }
    *slot = Some(value);
    Ok(())
}

/// Plans, executes and writes a decoded call: the whole JSON-RPC reply, whose
/// result is the rows (or the prebuilt result) or an `isError` result.
pub(crate) async fn call_tool(
    engine: EngineContext<'_>,
    session: &Session,
    headers: &HeaderMap,
    id: &RawValue,
    call: &Decoded,
    row_bytes: usize,
    era: Era,
) -> Vec<u8> {
    if let Decoded::Prebuilt(result) = call {
        return prebuilt_result(id, result, era);
    }
    let (request, outputs) = query_parts(call);
    let forwarded = forwarded_headers(headers);
    let outcome = match plan_call(engine, session, &forwarded, request) {
        Ok(queries) => {
            execute_write(
                engine,
                session,
                &forwarded,
                queries,
                &outputs,
                row_bytes,
                era,
                Some(id),
            )
            .await
        }
        Err(error) => Err(error),
    };
    match outcome {
        Ok(reply) => reply,
        Err(error) => error_result(id, &error.message(engine.expose_internal_errors), era),
    }
}

fn query_parts(call: &Decoded) -> (&QueryRequest, Outputs<'_>) {
    match call {
        Decoded::Prebuilt(_) => unreachable!("prebuilt tools have no query"),
        Decoded::Call(call) => (
            &call.request,
            Outputs::One(&call.shape, &call.process_response_as),
        ),
        Decoded::Queries(queries) => (&queries.request, Outputs::ByAlias(&queries.outputs)),
    }
}

/// How a call's queries are read and written.
enum Outputs<'c> {
    /// One query under the alias `tool`: `structuredContent` is its output.
    One(&'c RootShape, &'c ProcessResponseAs),
    /// Compact `query`: `structuredContent` has one member per alias.
    ByAlias(&'c [(Alias, QueryOutput)]),
}

impl Outputs<'_> {
    /// How execution reads the `RowSet` of the query `alias`.
    fn process_response_as(&self, alias: &Alias) -> Result<&ProcessResponseAs, CallError> {
        match self {
            Outputs::One(_, process_response_as) => Ok(process_response_as),
            Outputs::ByAlias(outputs) => outputs
                .iter()
                .find(|(name, _)| name == alias)
                .map(|(_, output)| &output.process_response_as)
                .ok_or(CallError::Internal("the plan has a query the call has not")),
        }
    }
}

type Queries = indexmap::IndexMap<Alias, QueryExecutionTree>;

fn plan_call(
    engine: EngineContext<'_>,
    session: &Session,
    forwarded: &HeaderMap,
    request: &QueryRequest,
) -> Result<Queries, CallError> {
    let tracer = tracing_util::global_tracer();
    let plan = tracer.in_span("plan", "Plan the tool call", SpanVisibility::User, || {
        plan::plan_query_request(request, engine.metadata, session, forwarded)
            .map_err(CallError::Plan)
    })?;
    let plan::ExecutionPlan::Queries(queries) = plan else {
        // No procedure is ever listed or decoded.
        return Err(CallError::Internal("a tool call planned a mutation"));
    };
    Ok(queries)
}

async fn execute_write(
    engine: EngineContext<'_>,
    session: &Session,
    forwarded: &HeaderMap,
    queries: Queries,
    outputs: &Outputs<'_>,
    row_bytes: usize,
    era: Era,
    id: Option<&RawValue>,
) -> Result<Vec<u8>, CallError> {
    let tracer = tracing_util::global_tracer();
    let results = tracer
        .in_span_async(
            "execute",
            "Execute the tool call",
            SpanVisibility::User,
            || Box::pin(execute_all(engine, session, forwarded, queries, outputs)),
        )
        .await?;
    tracer.in_span(
        "write",
        "Write the tool result",
        SpanVisibility::User,
        || match outputs {
            Outputs::One(shape, _) => {
                let response = results
                    .iter()
                    .find_map(|(alias, response)| {
                        (alias.as_str() == QUERY_ALIAS).then_some(response)
                    })
                    .ok_or(CallError::Internal("the tool call's query has no result"))?;
                write_rows(id, response, shape, row_bytes, era)
            }
            Outputs::ByAlias(outputs) => write_queries(id, &results, outputs, row_bytes, era),
        },
    )
}

/// Each query of the plan, concurrently when there are several.
async fn execute_all(
    engine: EngineContext<'_>,
    session: &Session,
    headers: &HeaderMap,
    queries: indexmap::IndexMap<Alias, QueryExecutionTree>,
    outputs: &Outputs<'_>,
) -> Result<Vec<(Alias, RawResponse)>, CallError> {
    let execute_one = |alias: Alias, execution_tree: QueryExecutionTree| async move {
        let ndc_query = NDCQueryExecution {
            execution_tree,
            execution_span_attribute: "MCP",
            field_span_attribute: alias.to_string(),
            process_response_as: outputs.process_response_as(&alias)?.clone(),
        };
        execute::resolve_ndc_query_execution(
            engine.http_context,
            &engine.metadata.plugin_configs,
            session,
            headers,
            ndc_query,
            None,
        )
        .await
        .map(|response| (alias, response))
        .map_err(CallError::Execute)
    };
    if queries.len() == 1 {
        let (alias, tree) = queries.into_iter().next().expect("one query");
        return Ok(vec![execute_one(alias, tree).await?]);
    }
    futures_util::future::try_join_all(
        queries
            .into_iter()
            .map(|(alias, tree)| execute_one(alias, tree)),
    )
    .await
}

/// The request's headers without `Authorization` (forwarding the client's
/// token to a connector is token passthrough, which 2026-07-28 forbids) and
/// without the MCP headers, which describe the MCP request, not the data
/// (ADR 0016, "Forwarded headers").
fn forwarded_headers(headers: &HeaderMap) -> HeaderMap {
    let mut forwarded = headers.clone();
    forwarded.remove(AUTHORIZATION);
    for name in [MCP_PROTOCOL_VERSION, MCP_METHOD, MCP_NAME] {
        forwarded.remove(name);
    }
    forwarded
}

const CALL_RESULT_HEAD: &[u8] = br#"{"resultType":"complete","content":[],"structuredContent":"#;
const ROWS_KEY: &[u8] = br#"{"rows":"#;
const ROW_KEY: &[u8] = br#"{"row":"#;
const RESULT_KEY: &[u8] = br#"{"result":"#;
const AGGREGATES_KEY: &[u8] = br#"{"aggregates":"#;
const GROUPS_KEY: &[u8] = br#"{"groups":"#;
/// Closes `structuredContent`, the result and the reply.
const CALL_RESULT_TAIL: &[u8] = b"}}}";

/// A legacy-era `CallToolResult` (2025-11-25, #106) up to
/// `structuredContent`'s value: no `resultType`, and its `content` comes after
/// it, as the text block that copies it.
const LEGACY_CALL_RESULT_HEAD: &[u8] = br#"{"structuredContent":"#;
/// Between `structuredContent`, closed, and its copy in the text block.
const LEGACY_TEXT_HEAD: &[u8] = br#","content":[{"type":"text","text":""#;
/// Closes the text, its block, `content`, the result and the reply.
const LEGACY_TEXT_TAIL: &[u8] = br#""}]}}"#;

/// Opens the `CallToolResult` of `era` up to `structuredContent`'s value, and
/// returns where that value starts in `out`.
fn open_result(out: &mut Vec<u8>, era: Era) -> usize {
    out.extend_from_slice(match era {
        Era::Modern => CALL_RESULT_HEAD,
        Era::Legacy => LEGACY_CALL_RESULT_HEAD,
    });
    out.len()
}

/// Closes `structuredContent`, whose value starts at `start` and is still
/// open, the result and the reply. In the legacy era the structured bytes,
/// already in `out`, are then copied once more, escaped, as one text block
/// (ADR 0016, "Writing the result"): 2025-11-25 clients may show the model
/// only `content`.
fn close_result(out: &mut Vec<u8>, start: usize, era: Era, enveloped: bool) {
    let tail = match era {
        Era::Modern => CALL_RESULT_TAIL,
        Era::Legacy => {
            out.push(b'}');
            let end = out.len();
            out.extend_from_slice(LEGACY_TEXT_HEAD);
            push_escaped(out, start, end);
            LEGACY_TEXT_TAIL
        }
    };
    // A cache fill serializes just the result object. Only a direct reply
    // also closes a JSON-RPC envelope.
    out.extend_from_slice(&tail[..tail.len() - usize::from(!enveloped)]);
}

/// Room for the output in a reply of `era`: twice it, and some escapes, for a
/// legacy reply's text block.
fn output_capacity(output: usize, era: Era) -> usize {
    match era {
        Era::Modern => output,
        Era::Legacy => output * 2 + output / 8 + LEGACY_TEXT_HEAD.len() + LEGACY_TEXT_TAIL.len(),
    }
}

/// Appends `out[start..end]`, JSON text, as the inside of a JSON string: `"` and
/// `\` escaped, and any control character, which JSON text holds only as
/// whitespace between tokens. Runs with nothing to escape are copied whole.
fn push_escaped(out: &mut Vec<u8>, start: usize, end: usize) {
    let mut from = start;
    for at in start..end {
        let byte = out[at];
        let short: &[u8] = match byte {
            b'"' => br#"\""#,
            b'\\' => br"\\",
            b'\n' => br"\n",
            b'\r' => br"\r",
            b'\t' => br"\t",
            0x00..=0x1f => b"",
            _ => continue,
        };
        out.extend_from_within(from..at);
        if short.is_empty() {
            out.extend_from_slice(&[
                b'\\',
                b'u',
                b'0',
                b'0',
                HEX[usize::from(byte >> 4)],
                HEX[usize::from(byte & 0x0f)],
            ]);
        } else {
            out.extend_from_slice(short);
        }
        from = at + 1;
    }
    out.extend_from_within(from..end);
}

const HEX: &[u8; 16] = b"0123456789abcdef";

/// The reply with the rows: the envelope and the `CallToolResult` up to
/// `structuredContent`'s member, then the rows written by `rowset-writer`
/// into the same buffer, then the closing braces (and, in the legacy era,
/// the text block). The buffer is sized from the tool's estimate of a row
/// and the number of rows the connector sent. On a write error the partial
/// bytes are dropped.
fn write_rows(
    id: Option<&RawValue>,
    response: &RawResponse,
    shape: &RootShape,
    row_bytes: usize,
    era: Era,
) -> Result<Vec<u8>, CallError> {
    let head = id.map(result_head).unwrap_or_default();
    let mut out = Vec::with_capacity(
        head.len()
            + CALL_RESULT_HEAD.len()
            + output_capacity(ROWS_KEY.len() + 2 + rows(response).max(1) * row_bytes, era)
            + CALL_RESULT_TAIL.len(),
    );
    out.extend_from_slice(&head);
    let start = open_result(&mut out, era);
    write_output(&mut out, response, shape)?;
    close_result(&mut out, start, era, id.is_some());
    Ok(out)
}

/// Compact `query`'s reply: `structuredContent` is `{"<alias>": {"rows" |
/// "aggregates" | "groups": …}, …}`, in the request's order, each written
/// straight from its query's rows into the one buffer.
fn write_queries(
    id: Option<&RawValue>,
    results: &[(Alias, RawResponse)],
    outputs: &[(Alias, QueryOutput)],
    row_bytes: usize,
    era: Era,
) -> Result<Vec<u8>, CallError> {
    let head = id.map(result_head).unwrap_or_default();
    let rows: usize = results
        .iter()
        .map(|(_, response)| rows(response).max(1))
        .sum();
    let mut out = Vec::with_capacity(
        head.len()
            + CALL_RESULT_HEAD.len()
            + output_capacity(outputs.len() * 64 + rows * row_bytes, era)
            + CALL_RESULT_TAIL.len(),
    );
    out.extend_from_slice(&head);
    let start = open_result(&mut out, era);
    out.push(b'{');
    for (i, (alias, output)) in outputs.iter().enumerate() {
        let response = results
            .iter()
            .find_map(|(name, response)| (name == alias).then_some(response))
            .ok_or(CallError::Internal("a query of the call has no result"))?;
        if i > 0 {
            out.push(b',');
        }
        serde_json::to_writer(&mut out, alias.as_str()).expect("a string serializes");
        out.push(b':');
        write_output(&mut out, response, &output.shape)?;
        out.push(b'}');
    }
    close_result(&mut out, start, era, id.is_some());
    Ok(out)
}

/// Rows, or groups, of a response's root `RowSet`; the one object of
/// aggregates counts as one.
fn rows(response: &RawResponse) -> usize {
    response.rowsets().first().map_or(0, |rowset| {
        rowset
            .rows
            .as_ref()
            .map(Vec::len)
            .or_else(|| rowset.groups.as_ref().map(Vec::len))
            .unwrap_or(1)
    })
}

/// `{"rows":` (or `row`, `result`, `aggregates`, `groups`, by the shape) and
/// the output written by `rowset-writer`, leaving the object open.
fn write_output(
    out: &mut Vec<u8>,
    response: &RawResponse,
    shape: &RootShape,
) -> Result<(), CallError> {
    out.extend_from_slice(match shape {
        RootShape::Rows {
            cardinality: Cardinality::One,
            ..
        } => ROW_KEY,
        RootShape::Command { .. } => RESULT_KEY,
        RootShape::Aggregates(_) => AGGREGATES_KEY,
        RootShape::Groups(_) => GROUPS_KEY,
        RootShape::Rows { .. } => ROWS_KEY,
    });
    // A function's forwarded response headers (`Written`) have no place in a
    // JSON-RPC reply: they are dropped.
    rowset_writer::write_response_to(out, response, shape).map_err(CallError::Write)?;
    Ok(())
}

/// What opens a 2026-07-28 `CallToolResult` before its own members.
const RESULT_TYPE_MEMBER: &[u8] = br#"{"resultType":"complete","#;

/// The reply around a prebuilt `CallToolResult` (`list_models`, `describe_model`).
/// Such a result is one text block already; in the legacy era it goes without
/// its `resultType`.
fn prebuilt_result(id: &RawValue, result: &[u8], era: Era) -> Vec<u8> {
    let head = result_head(id);
    let mut out = Vec::with_capacity(head.len() + result.len() + 1);
    out.extend_from_slice(&head);
    match (era, result.strip_prefix(RESULT_TYPE_MEMBER)) {
        (Era::Legacy, Some(members)) => {
            out.push(b'{');
            out.extend_from_slice(members);
        }
        _ => out.extend_from_slice(result),
    }
    out.push(b'}');
    out
}

/// The reply with an `isError` result and one text block (with no
/// `resultType` in the legacy era).
pub(crate) fn error_result(id: &RawValue, message: &str, era: Era) -> Vec<u8> {
    error_body(Some(id), message, era)
}

pub(crate) fn error_body(id: Option<&RawValue>, message: &str, era: Era) -> Vec<u8> {
    tracing_util::audit::failure(tracing_util::audit::Failure::Tool);
    let head = id.map(result_head).unwrap_or_default();
    let mut out = Vec::with_capacity(head.len() + message.len() + 96);
    out.extend_from_slice(&head);
    out.extend_from_slice(match era {
        Era::Modern => &br#"{"resultType":"complete","content":[{"type":"text","text":"#[..],
        Era::Legacy => &br#"{"content":[{"type":"text","text":"#[..],
    });
    serde_json::to_writer(&mut out, message).expect("a string serializes");
    out.extend_from_slice(br#"}],"isError":true}"#);
    if id.is_some() {
        out.push(b'}');
    }
    out
}

/// Why a decoded call did not give rows.
#[derive(Debug)]
pub(crate) enum CallError {
    Plan(plan::PlanError),
    Execute(execute::FieldError),
    Write(WriteError),
    Internal(&'static str),
}

impl CallError {
    /// The text of the `isError` result: an internal error's details only when
    /// the engine exposes them.
    fn message(&self, expose: engine_types::ExposeInternalErrors) -> String {
        match self {
            CallError::Execute(error) => error.to_error_response(expose).message,
            _ if self.visibility() == ErrorVisibility::Internal
                && expose == engine_types::ExposeInternalErrors::Censor =>
            {
                "internal error".to_owned()
            }
            _ => self.to_string(),
        }
    }
}

impl fmt::Display for CallError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CallError::Plan(error) => error.fmt(f),
            CallError::Execute(error) => error.fmt(f),
            CallError::Write(error) => write!(f, "the connector's response is malformed: {error}"),
            CallError::Internal(message) => f.write_str(message),
        }
    }
}

impl TraceableError for CallError {
    fn visibility(&self) -> ErrorVisibility {
        match self {
            CallError::Plan(error) => error.visibility(),
            CallError::Execute(error) => error.visibility(),
            CallError::Write(_) | CallError::Internal(_) => ErrorVisibility::Internal,
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::value::RawValue;
    use serde_json::{Value, json};

    use super::{Era, close_result, open_result, prebuilt_result, push_escaped};
    use crate::jsonrpc::result_head;

    /// A reply of `era` whose `structuredContent` is `open`, written as
    /// `write_output` leaves it: its object's last `}` not yet written.
    fn reply(era: Era, open: &str) -> String {
        let id: &RawValue = serde_json::from_str("7").expect("an id");
        let mut out = result_head(id);
        let start = open_result(&mut out, era);
        out.extend_from_slice(open.as_bytes());
        close_result(&mut out, start, era, true);
        String::from_utf8(out).expect("UTF-8")
    }

    #[test]
    fn a_legacy_result_copies_the_structured_bytes_into_one_text_block() {
        // Quotes and a backslash in a string, a non-ASCII character, and
        // whitespace between tokens, which a connector's raw values may carry.
        let open = "{\"rows\":[{\"Title\":\"say \\\"hi\\\" \\\\ caf\u{e9}\",\"n\":1},\n\t{\"Title\":null,\"n\":2}]";
        let structured = format!("{open}}}");

        // 2026-07-28: `structuredContent` only, as before.
        assert_eq!(
            reply(Era::Modern, open),
            format!(
                r#"{{"jsonrpc":"2.0","id":7,"result":{{"resultType":"complete","content":[],"structuredContent":{structured}}}}}"#
            )
        );

        // Legacy: no `resultType`; `structuredContent`, then the same bytes as
        // the one text block's text.
        let legacy = reply(Era::Legacy, open);
        let body: Value = serde_json::from_str(&legacy).expect("a JSON reply");
        let result = body["result"].as_object().expect("a result");
        let mut members: Vec<&str> = result.keys().map(String::as_str).collect();
        members.sort_unstable();
        assert_eq!(members, ["content", "structuredContent"], "{legacy}");
        assert_eq!(
            result["structuredContent"],
            serde_json::from_str::<Value>(&structured).expect("JSON"),
        );
        assert_eq!(
            result["content"],
            json!([{ "type": "text", "text": structured }]),
            "{legacy}"
        );
        assert_eq!(
            legacy,
            format!(
                r#"{{"jsonrpc":"2.0","id":7,"result":{{"structuredContent":{structured},"content":[{{"type":"text","text":{}}}]}}}}"#,
                serde_json::to_string(&structured).expect("a string")
            )
        );
    }

    #[test]
    fn a_control_character_is_escaped_as_a_unicode_escape() {
        let mut out = b"a\x01\"\\b\x1f".to_vec();
        let end = out.len();
        push_escaped(&mut out, 0, end);
        assert_eq!(&out[end..], br#"a\u0001\"\\b\u001f"#);
    }

    #[test]
    fn a_legacy_prebuilt_result_has_no_result_type() {
        let id: &RawValue = serde_json::from_str("\"x\"").expect("an id");
        let result = br#"{"resultType":"complete","content":[{"type":"text","text":"t"}]}"#;
        assert_eq!(
            prebuilt_result(id, result, Era::Modern),
            [
                &br#"{"jsonrpc":"2.0","id":"x","result":"#[..],
                &result[..],
                &b"}"[..]
            ]
            .concat()
        );
        assert_eq!(
            prebuilt_result(id, result, Era::Legacy),
            br#"{"jsonrpc":"2.0","id":"x","result":{"content":[{"type":"text","text":"t"}]}}"#
        );
    }
}
