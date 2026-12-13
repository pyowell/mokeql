//! AgentPrompt declarations compiled when metadata is loaded.
use indexmap::IndexMap;
use open_dds::permissions::Role;
use serde::de::{Error as _, MapAccess, Visitor};
use serde::{Deserialize, Serialize};
use serde_json::json;
use serde_json::value::RawValue;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use crate::cards::RoleResources;
use crate::catalog::{Prebuilt, Warning, server_info};
use crate::jsonrpc::{Era, INVALID_PARAMS, RpcError, result_head};
use crate::names::cut;
use crate::schema::Object;
use crate::settings::McpSettings;

#[path = "skills.rs"]
mod skills;
pub(crate) use skills::EXTENSION;
use skills::RoleSkills;

const MAX_BYTES: usize = 64 * 1024;
// Room for every byte escaped as \uXXXX, plus keys and the MCP envelope.
const MAX_GET_BYTES: usize = 512 * 1024;
const MAX_ARGUMENTS: usize = 64;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Prompts(Vec<Prompt>);

#[derive(Debug, Clone, PartialEq, Eq)]
struct Prompt {
    name: String,
    description: String,
    template: Arc<Template>,
    roles: BTreeSet<Role>,
}

#[derive(Debug, PartialEq, Eq)]
struct Argument {
    kind: Kind,
    required: bool,
    occurrences: usize,
}

/// With all arguments absent the literal text is the whole skill file.
/// Each slot inserts one argument at a UTF-8 boundary in that same text.
#[derive(Debug, PartialEq, Eq)]
struct Template {
    /// Keyed by argument name, at most MAX_ARGUMENTS declarations per template.
    arguments: IndexMap<String, Argument>,
    text: String,
    slots: Vec<Slot>,
}

#[derive(Debug, PartialEq, Eq)]
struct Slot {
    offset: usize,
    argument: usize,
}

impl Template {
    fn compile(mut input: &str, mut arguments: IndexMap<String, Argument>) -> Result<Self, String> {
        let mut text = String::with_capacity(input.len());
        let mut slots = Vec::new();
        while let Some((literal, rest)) = input.split_once("{{") {
            text.push_str(literal);
            if let Some(tail) = rest.strip_prefix("{{") {
                text.push_str("{{");
                input = tail;
                continue;
            }
            let (key, tail) = rest
                .split_once("}}")
                .ok_or("template: unclosed placeholder")?;
            if !identifier(key) {
                return Err(format!("template: invalid placeholder identifier '{key}'"));
            }
            let Some((argument, _, declaration)) = arguments.get_full_mut(key) else {
                return Err(format!("template: undeclared argument '{key}'"));
            };
            declaration.occurrences += 1;
            slots.push(Slot {
                offset: text.len(),
                argument,
            });
            input = tail;
        }
        text.push_str(input);
        if let Some((key, _)) = arguments.iter().find(|(_, arg)| arg.occurrences == 0) {
            return Err(format!("template: unused argument '{key}'"));
        }
        Ok(Self {
            arguments,
            text,
            slots,
        })
    }
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
enum Kind {
    String,
    Integer,
    Number,
    Boolean,
}

impl Kind {
    /// MCP sends strings. Check the spelling without normalizing the value.
    fn accepts(&self, value: &str) -> bool {
        match self {
            Self::String => true,
            Self::Boolean => matches!(value, "true" | "false"),
            Self::Integer => {
                let digits = value.strip_prefix('-').unwrap_or(value);
                !digits.is_empty()
                    && (digits.len() == 1 || !digits.starts_with('0'))
                    && digits.bytes().all(|b| b.is_ascii_digit())
            }
            Self::Number => {
                value.trim() == value && serde_json::from_str::<serde_json::Number>(value).is_ok()
            }
        }
    }
}

/// Only this role's prompts reach the request path. Identical tool visibility
/// says nothing about access to a prompt.
#[derive(Debug)]
pub(crate) struct RolePrompts {
    pub list: Prebuilt,
    pub skills: Option<RoleSkills>,
    /// Keyed by prompt name, one entry per visible declaration in this generation.
    allowed: BTreeMap<Box<str>, RolePrompt>,
}

#[derive(Debug)]
struct RolePrompt {
    description: Box<str>,
    template: Arc<Template>,
}

impl RolePrompts {
    pub fn get(
        &self,
        name: Option<&str>,
        body: &[u8],
        id: &RawValue,
        era: Era,
    ) -> Result<Vec<u8>, RpcError> {
        let prompt = name
            .and_then(|key| self.allowed.get(key))
            .ok_or_else(|| RpcError::new(INVALID_PARAMS, "Prompt not found"))?;
        if body.len() > MAX_GET_BYTES {
            return Err(RpcError::new(INVALID_PARAMS, "Prompt request too large"));
        }
        let request: GetRequest = serde_json::from_slice(body)
            .map_err(|_| RpcError::new(INVALID_PARAMS, "Invalid prompt arguments"))?;
        let text = prompt.template.render(&request.params.arguments)?;
        let mut out = result_head(id);
        out.reserve(text.len() + prompt.description.len() + 256);
        let mut result = Object::new(&mut out);
        if era == Era::Modern {
            result.str("resultType", "complete");
            serde_json::to_writer(
                result.key("_meta"),
                &json!({"io.modelcontextprotocol/serverInfo":server_info()}),
            )
            .expect("server info serializes");
        }
        result.str("description", &prompt.description);
        let messages = result.key("messages");
        messages.extend_from_slice(br#"[{"role":"user","content":{"type":"text","text":"#);
        serde_json::to_writer(&mut *messages, &text).expect("writing to a Vec");
        messages.extend_from_slice(b"}}]");
        result.end();
        out.push(b'}');
        Ok(out)
    }

    pub fn build(
        role: &Role,
        settings: &McpSettings,
        resources: &mut RoleResources,
        warnings: &mut BTreeSet<Warning>,
    ) -> Option<Box<Self>> {
        let allowed: BTreeMap<_, _> = settings
            .prompts
            .0
            .iter()
            .filter(|p| p.roles.contains(role))
            .map(|p| {
                let description = cut(&p.description, settings.max_description_chars);
                if matches!(description, Cow::Owned(_)) {
                    warnings.insert(Warning::PromptDescriptionCut {
                        role: role.clone(),
                        prompt: p.name.clone(),
                    });
                }
                (
                    Box::<str>::from(p.name.as_str()),
                    RolePrompt {
                        description: description.into_owned().into_boxed_str(),
                        template: Arc::clone(&p.template),
                    },
                )
            })
            .collect();
        if allowed.is_empty() {
            return None;
        }
        let prompts: Vec<_> = allowed
            .iter()
            .map(|(name, prompt)| {
                // Both protocol revisions describe arguments as strings.
                let arguments: Vec<_> = prompt
                    .template
                    .arguments
                    .iter()
                    .map(|(name, arg)| {
                        json!({"name": name, "description": arg.kind, "required": arg.required})
                    })
                    .collect();
                json!({"name": name, "description": prompt.description, "arguments": arguments})
            })
            .collect();
        let bytes = serde_json::to_vec(&prompts).expect("prompt descriptors serialize");
        let list = Prebuilt::scoped_result(&[("prompts", bytes)], settings, Some(role));
        let skills = RoleSkills::build(role, settings, resources, &allowed);
        Some(Box::new(Self {
            list,
            skills,
            allowed,
        }))
    }
}

#[derive(Deserialize)]
struct GetRequest {
    params: GetParams,
}

#[derive(Deserialize)]
struct GetParams {
    /// Keyed by argument name, at most MAX_ARGUMENTS entries for this request.
    #[serde(default, deserialize_with = "read_arguments")]
    arguments: BTreeMap<String, String>,
}

/// Ordinary map deserialization loses repeated keys, including escaped aliases.
fn read_arguments<'de, D: serde::Deserializer<'de>>(
    input: D,
) -> Result<BTreeMap<String, String>, D::Error> {
    struct Arguments;
    impl<'de> Visitor<'de> for Arguments {
        type Value = BTreeMap<String, String>;

        fn expecting(&self, fmt: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            fmt.write_str("an object of prompt argument strings")
        }

        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            let mut values = BTreeMap::new();
            while let Some(name) = map.next_key::<String>()? {
                if values.len() >= MAX_ARGUMENTS
                    || name.len() > 128
                    || values.insert(name, map.next_value()?).is_some()
                {
                    return Err(A::Error::custom("invalid or repeated prompt argument"));
                }
            }
            Ok(values)
        }
    }
    input.deserialize_map(Arguments)
}

impl Template {
    fn render(&self, arguments: &BTreeMap<String, String>) -> Result<String, RpcError> {
        if arguments
            .keys()
            .any(|key| !self.arguments.contains_key(key))
        {
            return Err(RpcError::new(INVALID_PARAMS, "Unknown prompt argument"));
        }
        let mut values = Vec::with_capacity(self.arguments.len());
        let mut len = self.text.len();
        for (key, arg) in &self.arguments {
            let value = match arguments.get(key) {
                None if !arg.required => "",
                Some(value) if arg.kind.accepts(value) => value.as_str(),
                _ => {
                    return Err(RpcError::new(
                        INVALID_PARAMS,
                        format!("Missing or invalid prompt argument '{key}'"),
                    ));
                }
            };
            len = len.saturating_add(value.len().saturating_mul(arg.occurrences));
            if len > MAX_BYTES {
                return Err(RpcError::new(INVALID_PARAMS, "Prompt too long"));
            }
            values.push(value);
        }
        let mut text = String::with_capacity(len);
        let mut start = 0;
        for slot in &self.slots {
            text.push_str(&self.text[start..slot.offset]);
            text.push_str(values[slot.argument]);
            start = slot.offset;
        }
        text.push_str(&self.text[start..]);
        Ok(text)
    }
}

fn identifier(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == b'_')
        && bytes.all(|c| c.is_ascii_alphanumeric() || c == b'_')
}

impl Prompts {
    /// Resolve argument names in declaration order, also the listing order.
    pub fn compile(
        &mut self,
        name: String,
        description: String,
        declarations: impl Iterator<Item = (String, String, bool)>,
        template: &str,
        roles: BTreeSet<Role>,
    ) -> Result<(), String> {
        if template.len() > MAX_BYTES {
            return Err(format!("template exceeds {MAX_BYTES} bytes"));
        }
        if description.trim().is_empty() || description.chars().count() > 1024 {
            return Err("description must have 1 to 1024 characters and cannot be blank".into());
        }
        let mut arguments = IndexMap::new();
        for (i, (key, kind, required)) in declarations.enumerate() {
            if i >= MAX_ARGUMENTS {
                return Err(format!("at most {MAX_ARGUMENTS} arguments are allowed"));
            }
            if !identifier(&key) || key.len() > 128 {
                return Err(format!("arguments[{i}]: invalid identifier '{key}'"));
            }
            let kind = match kind.as_str() {
                "string" => Kind::String,
                "integer" => Kind::Integer,
                "number" => Kind::Number,
                "boolean" => Kind::Boolean,
                _ => return Err(format!("arguments[{i}] '{key}': unsupported type '{kind}'")),
            };
            if arguments.contains_key(&key) {
                return Err(format!("arguments[{i}]: duplicate argument '{key}'"));
            }
            arguments.insert(
                key,
                Argument {
                    kind,
                    required,
                    occurrences: 0,
                },
            );
        }
        let template = Arc::new(Template::compile(template, arguments)?);
        self.0.push(Prompt {
            name,
            description,
            template,
            roles,
        });
        Ok(())
    }
}
