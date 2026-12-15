//! Opt-in HTTP methods only. No entry in the ordinary or stdio tool tables.
use super::*;
use crate::McpSettings;
pub use crate::call::snapshot::Snapshot;
use serde_json::Value;
use sha2::{Digest as _, Sha256};
use std::collections::BTreeMap;

pub const PREFIX: &str = "mokeql://working-set/";
const CREATE: &str = "create_working_set";
const DROP: &str = "drop_working_set";
pub const MISSING: &str = "Working set not found. Create a new set.";

/// One entry per eligible configured role at publication. No caller-supplied keys.
pub struct Discovery(BTreeMap<Role, Prebuilt>);

impl Discovery {
    pub fn build(catalog: &Catalog) -> Option<Self> {
        let mut lists = BTreeMap::new();
        let annotations: Value = serde_json::from_slice(crate::schema::ANNOTATIONS).ok()?;
        for name in &catalog.working_sets.as_ref()?.roles {
            let role = Role::new(name);
            let visible = catalog.role(&role);
            if !visible.tools.values().any(|tool| match tool {
                CompiledTool::Query(_) => true,
                CompiledTool::CompactQuery(query) => !query.models.is_empty(),
                _ => false,
            }) {
                continue;
            }
            let mut data: Value = serde_json::from_slice(&visible.tools_list.body).ok()?;
            let tools = data["tools"].as_array_mut()?;
            tools.push(json!({
                "name":CREATE,"description":"Save a private snapshot of one visible model query. Read its URI with resources/read.",
                "annotations":annotations,
                "inputSchema":{"type":"object","additionalProperties":false,"required":["tool","arguments"],
                    "properties":{"tool":{"type":"string"},"arguments":{"type":"object"},
                    "pageSize":{"type":"integer","minimum":1,"maximum":1000,"default":100}}}
            }));
            tools.push(json!({
                "name":DROP,"description":"Release a private snapshot using its original URI.",
                "annotations":annotations,
                "inputSchema":{"type":"object","additionalProperties":false,"required":["uri"],
                    "properties":{"uri":{"type":"string"}}}
            }));
            let hash = Sha256::new()
                .chain_update(b"working-sets\0")
                .chain_update(visible.tools_list.etag.as_bytes())
                .chain_update(name.as_bytes());
            let settings = McpSettings {
                ttl_ms: 0,
                ..McpSettings::default()
            };
            lists.insert(
                role,
                Prebuilt::hashed_result(
                    &[("tools", serde_json::to_vec(tools).ok()?)],
                    &settings,
                    hash,
                ),
            );
        }
        (!lists.is_empty()).then_some(Self(lists))
    }

    pub fn eligible(&self, role: &Role) -> bool {
        self.0.contains_key(role)
    }

    pub fn list(&self, catalog: &Catalog, role: &Role, live: bool, request: &Request) -> Response {
        let base = &catalog.role(role).tools_list;
        let list = self.0.get(role).filter(|_| live).unwrap_or(base);
        match request.era {
            Era::Modern => prebuilt_response(&request.id, list),
            Era::Legacy => legacy::result_response(
                &request.id,
                legacy::LegacyResult::Members(list.legacy_members()),
            ),
        }
    }
}

pub struct Request {
    pub action: Action,
    arguments: Option<Box<RawValue>>,
    id: Box<RawValue>,
    era: Era,
}

impl Request {
    /// Use the exact HTTP envelope checks, including the complete modern URI
    /// mirror. Invalid envelopes remain with the ordinary protocol handler.
    pub fn parse(headers: &HeaderMap, body: &[u8]) -> Option<Self> {
        let headers = McpHeaders::find(headers);
        let (era, read) = if headers.legacy() {
            (
                Era::Legacy,
                read_request::<_, true>(&headers, body, envelope),
            )
        } else {
            (
                Era::Modern,
                read_request::<_, false>(&headers, body, envelope),
            )
        };
        let (request, arguments) = read.ok()??;
        let action = match request.method.as_ref() {
            "tools/list" if !request.params.cursor => Action::List,
            "tools/call" => match request.params.name.as_deref()? {
                CREATE => Action::Create,
                DROP => Action::Drop,
                _ => return None,
            },
            "resources/read" => {
                let uri = request.params.uri?;
                if !uri.starts_with(PREFIX) {
                    return None;
                }
                Action::Read(uri.into_owned())
            }
            _ => return None,
        };
        Some(Self {
            id: request.id.to_owned(),
            era,
            action,
            arguments: arguments.map(ToOwned::to_owned),
        })
    }
}

pub enum Action {
    List,
    Create,
    Read(String),
    Drop,
}

#[derive(Clone, Copy)]
pub enum Refusal {
    Principal,
    Lifetime,
    InvalidQuery,
    PageSize,
    TooLarge,
    Quota,
    Capacity,
    TempUnsupported,
    Missing,
    Unavailable,
}

impl Refusal {
    fn message(&self) -> &'static str {
        match self {
            Self::Principal => {
                "WORKING_SET_PRINCIPAL_REQUIRED Authenticate with a verified principal."
            }
            Self::Lifetime => {
                "WORKING_SET_LIFETIME_UNSUPPORTED A supported owner lifetime is required."
            }
            Self::InvalidQuery => {
                "WORKING_SET_INVALID_QUERY Supply one visible model query and its arguments."
            }
            Self::PageSize => "WORKING_SET_PAGE_SIZE Supply an integer from 1 through 1000.",
            Self::TooLarge => "WORKING_SET_TOO_LARGE Narrow the query.",
            Self::Quota => "WORKING_SET_QUOTA Drop a set or wait for expiry.",
            Self::Capacity => "WORKING_SET_CAPACITY Retry later.",
            Self::TempUnsupported => "WORKING_SET_TEMP_UNSUPPORTED Request fewer rows or fields.",
            Self::Missing => "WORKING_SET_NOT_FOUND Cannot access this working set.",
            Self::Unavailable => "WORKING_SET_UNAVAILABLE Retry later.",
        }
    }
}

impl Request {
    pub fn query(
        &self,
        catalog: &Catalog,
        role: &Role,
    ) -> Result<(crate::DecodedCall, usize), Refusal> {
        #[derive(serde::Deserialize)]
        #[serde(rename_all = "camelCase", deny_unknown_fields)]
        struct Save<'a> {
            tool: String,
            #[serde(borrow)]
            arguments: &'a RawValue,
            #[serde(default = "default_size")]
            page_size: Value,
        }
        fn default_size() -> Value {
            json!(100)
        }
        let save: Save = serde_json::from_str(self.args()?).map_err(|_| Refusal::InvalidQuery)?;
        let size = save
            .page_size
            .as_u64()
            .filter(|n| (1..=1000).contains(n))
            .and_then(|n| usize::try_from(n).ok())
            .ok_or(Refusal::PageSize)?;
        let tool = catalog
            .role(role)
            .tools
            .get(save.tool.as_str())
            .ok_or(Refusal::InvalidQuery)?;
        if !matches!(tool, CompiledTool::Query(_) | CompiledTool::CompactQuery(_)) {
            return Err(Refusal::InvalidQuery);
        }
        let call = match tool.decode(save.arguments.get().as_bytes()) {
            Ok(Decoded::Call(call)) => call,
            Ok(Decoded::Queries(mut call)) if call.outputs.len() == 1 => {
                let (_, output) = call.outputs.pop().ok_or(Refusal::InvalidQuery)?;
                crate::DecodedCall {
                    request: call.request,
                    shape: Arc::new(output.shape),
                    process_response_as: output.process_response_as,
                }
            }
            _ => return Err(Refusal::InvalidQuery),
        };
        let open_dds::query::QueryRequest::V1(request) = &call.request;
        if request.queries.len() != 1
            || !matches!(request.queries[0], open_dds::query::Query::Model(_))
        {
            return Err(Refusal::InvalidQuery);
        }
        Ok((call, size))
    }

    fn args(&self) -> Result<&str, Refusal> {
        self.arguments
            .as_deref()
            .map(RawValue::get)
            .filter(|s| s.starts_with('{'))
            .ok_or(Refusal::InvalidQuery)
    }

    pub fn original(&self) -> Result<String, Refusal> {
        #[derive(serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Release {
            uri: String,
        }
        serde_json::from_str::<Release>(self.args().map_err(|_| Refusal::Missing)?)
            .map(|v| v.uri)
            .map_err(|_| Refusal::Missing)
    }

    pub fn refuse(&self, error: Refusal) -> Response {
        if matches!(self.action, Action::Read(_)) {
            let rpc = match error {
                Refusal::Missing => RpcError::new(INVALID_PARAMS, MISSING),
                _ => RpcError::new(INTERNAL_ERROR, "Working set unavailable"),
            };
            return reply_error(&self.id, &rpc);
        }
        json_response(
            StatusCode::OK,
            call::error_result(&self.id, error.message(), self.era),
            None,
        )
    }

    pub fn success(&self, content: &Value) -> Response {
        let result = match self.era {
            Era::Modern => {
                json!({"resultType":"complete","content":[],"structuredContent":content})
            }
            Era::Legacy => {
                json!({"content":[{"type":"text","text":content.to_string()}],"structuredContent":content})
            }
        };
        json_response(StatusCode::OK, self.encode(&result), None)
    }

    fn encode(&self, result: &Value) -> Vec<u8> {
        let mut out = result_head(&self.id);
        serde_json::to_writer(&mut out, result).expect("JSON value");
        out.push(b'}');
        out
    }

    pub fn page(&self, uri: &str, rows: &[u8], next: Option<&str>) -> Vec<u8> {
        let rows = std::str::from_utf8(rows).expect("validated JSON array");
        let next = serde_json::to_string(&next).expect("optional URI");
        let text = format!(r#"{{"rows":{rows},"nextUri":{next}}}"#);
        let mut result =
            json!({"contents":[{"uri":uri,"mimeType":"application/json","text":text}]});
        if self.era == Era::Modern {
            result["resultType"] = json!("complete");
            result["ttlMs"] = json!(0);
            result["cacheScope"] = json!("private");
            result["_meta"] =
                json!({"io.modelcontextprotocol/serverInfo":crate::catalog::server_info()});
        }
        self.encode(&result)
    }
}
