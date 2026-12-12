//! The context resources of a role (spec 10, "Resources and prompts"; ADR 0016,
//! "The per-role catalog"): `mokeql://schema`, the role's models with their
//! fields and relationships, and `mokeql://model/{name}`, one model's card.
//!
//! Each is one Markdown text resource, written once per role in
//! `Catalog::new` and answered from prebuilt bytes. Markdown, not JSON: agents
//! read these as files (also through mcpfs), and a table states each field's
//! name, type, operators and description once, where JSON repeats every key on
//! every row.
//!
//! A model card combines OpenDD with its filtered AgentContext, effective
//! guardrails and related terms. The same view supplies `mokeql://context/{model}`
//! and `mokeql://glossary/{name}` when the role sees content.
//!
//! What a role sees is [`RoleView`]'s, the same rules as its tools: a model,
//! field or relationship the role cannot see is in none of its resources.

use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap};
use std::fmt::Write as _;
use std::hash::{BuildHasherDefault, Hasher};
use std::sync::Arc;

use bytes::Bytes;
use indexmap::IndexMap;
use metadata_resolve::{QualifiedBaseType, QualifiedTypeName, QualifiedTypeReference};
use open_dds::types::InbuiltType;

use crate::catalog::{Prebuilt, Warning};
use crate::compact::text_result;
use crate::names::cut;
use crate::schema::Object;
use crate::settings::McpSettings;
use crate::tools::{ModelKey, model_key};
use crate::visibility::{Entry, ModelView, RoleView, is_array};

/// The URI of the schema summary.
pub(crate) const SCHEMA_URI: &str = "mokeql://schema";
/// The prefix of a model card's URI; the model's OpenDD name follows.
pub(crate) const MODEL_URI_PREFIX: &str = "mokeql://model/";
/// The MIME type of every context resource.
const MIME_TYPE: &str = "text/markdown";

/// A role's context resources: the `resources` array of `resources/list`, the
/// `resourceTemplates` array of `resources/templates/list`, and each
/// `resources/read` result by URI.
pub(crate) struct RoleResources {
    pub list: Vec<u8>,
    pub templates: Vec<u8>,
    pub read: ResourceMap,
    /// Compact mode's `describe_model` results, by model name: each card as
    /// a `CallToolResult`.
    pub describe: IndexMap<Box<str>, Bytes>,
}

/// What the metadata kinds add to a model's card: AgentContext's text,
/// guardrails beyond the row limits, and the Glossary terms the model uses.
#[derive(Default)]
pub(crate) struct CardContext<'a> {
    /// AgentContext: business rules and outside docs for the model.
    pub agent_context: Option<&'a str>,
    /// Guardrails, one line each, after the row limits.
    pub guardrails: Vec<&'a str>,
    /// Glossary terms and their definitions.
    pub glossary: Vec<(&'a str, &'a str)>,
}

/// One model's card and its share of the schema summary, built once per
/// distinct view of the model ([`model_key`]) and reused by every role that
/// sees the model the same way.
pub(crate) struct BuiltCard {
    /// The `resources/read` result.
    read: Prebuilt,
    context: Option<Resource>,
    /// The same card as `describe_model`'s `CallToolResult`.
    describe: Bytes,
    /// The model's `resources/list` entry.
    entry: Vec<u8>,
    /// The model's section of `mokeql://schema`.
    summary: String,
    warnings: Vec<Warning>,
}

/// [`BuiltCard`]s by the view they were built from.
pub(crate) struct CardCache {
    cards: HashMap<ModelKey, BuiltCard>,
    glossaries: HashMap<(String, u64, Vec<Arc<Entry>>), Resource>,
}

impl CardCache {
    pub fn new() -> Self {
        Self {
            cards: HashMap::new(),
            glossaries: HashMap::new(),
        }
    }
}

struct Resource {
    uri: Box<str>,
    read: Prebuilt,
    entry: Vec<u8>,
}

impl Resource {
    fn new(settings: &McpSettings, kind: &str, name: &str, text: &str) -> Self {
        let uri = format!("mokeql://{kind}/{name}");
        let title = format!("{name} {kind}");
        let mut entry = Vec::new();
        write_entry(&mut entry, &uri, name, &title, &title, text.len());
        let read = read_result(settings, &uri, text);
        Self {
            uri: uri.into_boxed_str(),
            entry,
            read,
        }
    }

    fn list(&self, entries: &mut Vec<u8>, map: &mut ResourceMap) {
        entries.push(b',');
        entries.extend_from_slice(&self.entry);
        map.insert(self.uri.clone(), self.read.clone());
    }
}

/// Builds every context resource `view` allows.
pub(crate) fn build(
    settings: &McpSettings,
    role: &open_dds::permissions::Role,
    view: &RoleView<'_>,
    cache: &mut CardCache,
    warnings: &mut BTreeSet<Warning>,
) -> RoleResources {
    warnings.extend(view.warnings.iter().cloned());
    let mut read =
        ResourceMap::with_capacity_and_hasher(view.models.len() + 1, BuildHasherDefault::default());
    let mut schema = String::with_capacity(256 * view.models.len() + 256);
    schema.push_str(
        "# Schema\n\nThe models this role can read, with their fields and relationships. \
         Each model's card, `mokeql://model/{name}`, adds field descriptions, the \
         operators `where` takes, sortable fields, unique identifiers and row limits.\n",
    );
    if view.models.is_empty() {
        schema.push_str("\nThis role can read no models.\n");
    }
    // The model entries of `resources/list`, each after a comma.
    let mut models: Vec<u8> = Vec::with_capacity(160 * view.models.len());
    let mut has_context = false;
    let mut describe = IndexMap::with_capacity(view.models.len());
    for model in &view.models {
        let uri = model_uri(model);
        if read.contains_key(uri.as_str()) {
            // Two models of different subgraphs with one name: the first keeps the URI.
            warnings.insert(Warning::ResourceNameClash {
                role: role.clone(),
                resource: uri,
            });
            continue;
        }
        let built = cache
            .cards
            .entry(model_key(view, model))
            .or_insert_with(|| build_card(settings, view, model, &uri));
        for warning in &built.warnings {
            warnings.insert(warning.clone());
        }
        schema.push_str(&built.summary);
        models.push(b',');
        models.extend_from_slice(&built.entry);
        if let Some(context) = &built.context {
            has_context = true;
            context.list(&mut models, &mut read);
        }
        describe.insert(
            model.model.model.name.name.as_str().into(),
            built.describe.clone(),
        );
        read.insert(uri.into_boxed_str(), built.read.clone());
    }

    for (name, terms) in &view.glossaries {
        cache
            .glossaries
            .entry((name.clone(), settings.ttl_ms, terms.clone()))
            .or_insert_with(|| {
                let mut text = format!("# {name}\n\n");
                for term in terms {
                    let _ = write!(
                        text,
                        "- **{}**: {}",
                        escape(&term.term),
                        escape(&term.definition)
                    );
                    for target in &term.targets {
                        let _ = write!(text, " `{target}`");
                    }
                    text.push('\n');
                }
                Resource::new(settings, "glossary", name, &text)
            })
            .list(&mut models, &mut read);
    }
    let schema_read = read_result(settings, SCHEMA_URI, &schema);
    let mut entries: Vec<u8> = Vec::with_capacity(models.len() + 256);
    entries.push(b'[');
    write_entry(
        &mut entries,
        SCHEMA_URI,
        "schema",
        "Schema",
        "The models this role can read, with their fields and relationships.",
        schema.len(),
    );
    entries.extend_from_slice(&models);
    entries.push(b']');
    read.insert(SCHEMA_URI.into(), schema_read);

    let mut templates = Vec::with_capacity(320);
    templates.push(b'[');
    let mut object = Object::new(&mut templates);
    object.str("uriTemplate", "mokeql://model/{name}");
    object.str("name", "model");
    object.str("title", "Model card");
    object.str(
        "description",
        "One model's card: fields with types and descriptions, the operators `where` \
         takes, sortable fields, relationships, unique identifiers and row limits. \
         {name} is a model name from mokeql://schema.",
    );
    object.str("mimeType", MIME_TYPE);
    object.end();
    for (enabled, kind, template) in [
        (has_context, "context", "mokeql://context/{model}"),
        (
            !view.glossaries.is_empty(),
            "glossary",
            "mokeql://glossary/{name}",
        ),
    ] {
        if enabled {
            templates.push(b',');
            let mut object = Object::new(&mut templates);
            object.str("uriTemplate", template);
            object.str("name", kind);
            object.str("mimeType", MIME_TYPE);
            object.end();
        }
    }
    templates.push(b']');

    RoleResources {
        list: entries,
        templates,
        read,
        describe,
    }
}

/// `mokeql://model/<name>`. OpenDD names are identifiers, so nothing needs escaping.
fn model_uri(model: &ModelView<'_>) -> String {
    format!("{MODEL_URI_PREFIX}{}", model.model.model.name.name)
}

fn build_card(
    settings: &McpSettings,
    view: &RoleView<'_>,
    model: &ModelView<'_>,
    uri: &str,
) -> BuiltCard {
    let mut warnings = BTreeSet::new();
    let mut lines = String::new();
    let mut glossary = Vec::new();
    if let Some(filtered) = &model.context {
        if !filtered.summary.is_empty() {
            let _ = writeln!(lines, "- {}", escape(&filtered.summary));
        }
        for line in &filtered.lines {
            let _ = writeln!(lines, "- {}", escape(line));
        }
        for (name, note) in &filtered.fields {
            let _ = writeln!(lines, "- `{name}`: {}", escape(note));
        }
        for (name, note) in &filtered.arguments {
            let _ = writeln!(lines, "- Argument `{name}`: {}", escape(note));
        }
        for (name, note) in &filtered.relationships {
            let _ = writeln!(lines, "- `{name}`: {}", escape(note));
        }
        for term in &filtered.terms {
            glossary.push((escape(&term.term), escape(&term.definition)));
        }
    }
    let required = model
        .limits
        .required_filters
        .iter()
        .filter_map(|i| model.fields.get(i))
        .map(|f| format!("Required root filter: `{}`.", f.name))
        .collect::<Vec<_>>();
    let context = CardContext {
        agent_context: (!lines.is_empty()).then_some(lines.as_str()),
        glossary: glossary
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect(),
        guardrails: required.iter().map(String::as_str).collect(),
    };
    let text = model_card(settings, view, model, &context, &mut |what| {
        warnings.insert(Warning::ResourceDescriptionCut {
            resource: uri.to_owned(),
            what: what.to_owned(),
        });
    });
    let name = model.model.model.name.name.as_str();
    let one_line = crate::visibility::description(
        model.model.description.as_deref(),
        model.context.as_ref().map(|c| c.summary.as_str()),
    )
    .map(|text| {
        let line = one_line(&text, settings.max_description_chars);
        if model
            .context
            .as_ref()
            .is_some_and(|c| !c.summary.is_empty())
            && first_line(&text).len() > line.len()
        {
            warnings.insert(Warning::ResourceDescriptionCut {
                resource: uri.to_owned(),
                what: "summary".into(),
            });
        }
        line
    });
    let mut entry = Vec::with_capacity(256);
    write_entry(
        &mut entry,
        uri,
        name,
        &format!("{name} model card"),
        &one_line
            .clone()
            .unwrap_or_else(|| format!("Fields, operators, relationships and limits of {name}.")),
        text.len(),
    );
    let guarded = model.context.as_ref().is_some_and(|c| c.guarded);
    let context = if lines.is_empty() && !guarded {
        None
    } else {
        let mut body = format!("# {name}\n");
        if guarded {
            write_limits(&mut body, model);
        }
        write_context(&mut body, &context);
        Some(Resource::new(settings, "context", name, &body))
    };
    BuiltCard {
        context,
        read: read_result(settings, uri, &text),
        describe: text_result(&text),
        entry,
        summary: summary(view, model, one_line.as_deref()),
        warnings: warnings.into_iter().collect(),
    }
}

/// One model's card, as Markdown: what an agent needs to write `fields`,
/// `where`, `order_by` and `include` for the model. Compact mode's
/// `describe_model` returns the same text. `cut_warning` is told about each
/// description cut to `max_description_chars`.
pub(crate) fn model_card(
    settings: &McpSettings,
    view: &RoleView<'_>,
    model: &ModelView<'_>,
    context: &CardContext<'_>,
    cut_warning: &mut dyn FnMut(&str),
) -> String {
    let max = settings.max_description_chars;
    let mut describe = |what: &str, text: &str| -> String {
        let text = cut(text, max);
        if matches!(text, Cow::Owned(_)) {
            cut_warning(what);
        }
        text.into_owned()
    };
    let name = &model.model.model.name;
    let mut out = String::with_capacity(1024 + 160 * model.fields.len());
    let _ = writeln!(out, "# {}\n", name.name);
    if let Some(text) = model.model.description.as_deref() {
        let text = describe("description", text);
        let _ = writeln!(out, "{}\n", text.trim());
    }
    let _ = writeln!(
        out,
        "Model `{}` of subgraph `{}`. Names below are written as `fields`, `where`, \
         `order_by` and `include` take them.",
        name.name, name.subgraph
    );

    if !model.fields.is_empty() {
        out.push_str(
            "\n## Fields\n\n| Field | Type | `where` operators | Sortable | Description |\n\
             | --- | --- | --- | --- | --- |\n",
        );
        for field in &model.fields {
            let _ = write!(
                out,
                "| `{}` | `{}` | ",
                field.name,
                type_name(&field.definition.field_type)
            );
            match field.comparison {
                Some(comparison) => {
                    for operator in comparison.operators.keys() {
                        let _ = write!(out, "`{operator}`, ");
                    }
                    out.push_str("`_is_null`");
                }
                None => out.push('-'),
            }
            out.push_str(if field.orderable {
                " | yes | "
            } else {
                " | - | "
            });
            if let Some(text) = field.definition.description.as_deref() {
                cell(
                    &mut out,
                    &describe(&format!("description of field {}", field.name), text),
                );
            }
            out.push_str(" |\n");
        }
        if model.logical_operators {
            out.push_str("\n`where` also takes `_and`, `_or` and `_not`.\n");
        }
    }

    if !model.relationships.is_empty() {
        out.push_str(
            "\n## Relationships\n\nEach target's card is `mokeql://model/{name}`. \
             In `where`, a relationship marked filterable takes the target's fields.\n\n\
             | Relationship | Returns | Target model | Filterable | Description |\n\
             | --- | --- | --- | --- | --- |\n",
        );
        for relationship in &model.relationships {
            let target = &view.models[relationship.target_model].model.model.name;
            let _ = write!(
                out,
                "| `{}` | {} | `{}`",
                relationship.name,
                if is_array(relationship) {
                    "many rows"
                } else {
                    "one row"
                },
                target.name,
            );
            // A target of another subgraph says so: a `QueryRequest` names a
            // model by subgraph and name.
            if target.subgraph != name.subgraph {
                let _ = write!(out, " of subgraph `{}`", target.subgraph);
            }
            let _ = write!(
                out,
                " | {} | ",
                if relationship.comparable { "yes" } else { "-" }
            );
            if let Some(text) = relationship.description {
                cell(
                    &mut out,
                    &describe(
                        &format!("description of relationship {}", relationship.name),
                        text,
                    ),
                );
            }
            out.push_str(" |\n");
        }
    }

    // A unique identifier is listed when the role sees each of its fields.
    let mut keys = model
        .model
        .model
        .unique_identifiers
        .iter()
        .filter(|identifier| {
            identifier
                .keys()
                .all(|key| model.fields.iter().any(|field| field.name == key))
        })
        .peekable();
    if keys.peek().is_some() {
        out.push_str("\n## Unique identifiers\n\n");
        for identifier in keys {
            out.push_str("- ");
            for (i, field) in identifier.keys().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                let _ = write!(out, "`{field}`");
            }
            out.push('\n');
        }
    }

    if !model.arguments.is_empty() {
        out.push_str(
            "\n## Arguments\n\n| Argument | Type | Required | Description |\n\
             | --- | --- | --- | --- |\n",
        );
        for argument in &model.arguments {
            let _ = write!(
                out,
                "| `{}` | `{}` | {} | ",
                argument.name,
                type_name(argument.argument_type),
                if argument.argument_type.nullable {
                    "-"
                } else {
                    "yes"
                },
            );
            if let Some(text) = argument.description {
                cell(
                    &mut out,
                    &describe(&format!("description of argument {}", argument.name), text),
                );
            }
            out.push_str(" |\n");
        }
    }

    write_limits(&mut out, model);
    write_context(&mut out, context);
    out
}

fn write_limits(out: &mut String, model: &ModelView<'_>) {
    let _ = write!(
        out,
        "\n## Guardrails\n\n- Rows per query: {} unless `limit` says otherwise, at most {}.\n",
        model.limits.default_limit, model.limits.max_limit
    );
}

/// Additional guardrails, AgentContext and related Glossary terms.
fn write_context(out: &mut String, context: &CardContext<'_>) {
    for guardrail in &context.guardrails {
        let _ = writeln!(out, "- {guardrail}");
    }
    if let Some(text) = context.agent_context {
        let _ = writeln!(out, "\n## Context\n\n{}", text.trim());
    }
    if !context.glossary.is_empty() {
        out.push_str("\n## Glossary\n\n");
        for (term, definition) in &context.glossary {
            let _ = writeln!(out, "- **{term}**: {definition}");
        }
    }
}

/// The model's section of `mokeql://schema`.
fn summary(view: &RoleView<'_>, model: &ModelView<'_>, one_line: Option<&str>) -> String {
    let mut out = String::with_capacity(128 + 24 * model.fields.len());
    let _ = writeln!(out, "\n## {}\n", model.model.model.name.name);
    if let Some(text) = one_line {
        let _ = writeln!(
            out,
            "{}\n",
            markdown_summary(text, model.model.description.as_deref())
        );
    }
    out.push_str("- Fields:");
    for (i, field) in model.fields.iter().enumerate() {
        out.push_str(if i == 0 { " " } else { ", " });
        let _ = write!(
            out,
            "`{}` {}",
            field.name,
            type_name(&field.definition.field_type)
        );
    }
    if model.fields.is_empty() {
        out.push_str(" none");
    }
    out.push('\n');
    if !model.relationships.is_empty() {
        out.push_str("- Relationships:");
        for (i, relationship) in model.relationships.iter().enumerate() {
            out.push_str(if i == 0 { " " } else { ", " });
            let _ = write!(
                out,
                "`{}` to `{}` ({})",
                relationship.name,
                view.models[relationship.target_model].model.model.name.name,
                if is_array(relationship) {
                    "many"
                } else {
                    "one"
                }
            );
        }
        out.push('\n');
    }
    out
}

/// Only the appended context is inline Markdown. OpenDD descriptions
/// already support Markdown and must keep their original formatting.
pub(crate) fn markdown_summary<'a>(line: &'a str, base: Option<&str>) -> Cow<'a, str> {
    let prefix = base.map_or(0, |s| s.trim_start().len());
    if prefix >= line.len() {
        return Cow::Borrowed(line);
    }
    let (base, note) = line.split_at(prefix);
    Cow::Owned(if base.is_empty() {
        escape(note)
    } else {
        format!("{base} {}", escape(note))
    })
}

/// Treat metadata as inline text, including in Markdown tables.
pub(crate) fn escape(text: &str) -> String {
    let mut out = String::new();
    for part in text.trim().split_inclusive(char::is_whitespace) {
        let word = part.trim_end();
        // A Markdown autolink keeps URL punctuation literal. Never let
        // metadata close the angle brackets or insert another tag.
        if word.starts_with("http")
            && !word.contains(['<', '>'])
            && let Ok(uri) = word.parse::<http::Uri>()
            && matches!(uri.scheme_str(), Some("http" | "https"))
            && uri.host().is_some()
        {
            let _ = write!(out, "<{word}>");
            if word.len() != part.len() {
                out.push(' ');
            }
            continue;
        }
        for ch in part.chars() {
            if r"\`*_[]<>#|~".contains(ch) {
                out.push('\\');
            }
            out.push(if ch.is_control() { ' ' } else { ch });
        }
    }
    out
}

/// The first line of `text`, cut to `max` characters.
pub(crate) fn one_line(text: &str, max: usize) -> String {
    cut(first_line(text), max).into_owned()
}

pub(crate) fn first_line(text: &str) -> &str {
    text.trim().lines().next().unwrap_or_default().trim()
}

/// `text` as one Markdown table cell: on one line, with `|` escaped.
fn cell(out: &mut String, text: &str) {
    let mut space = false;
    for c in text.trim().chars() {
        match c {
            '\n' | '\r' | '\t' => space = true,
            _ => {
                if space {
                    out.push(' ');
                    space = false;
                }
                if c == '|' {
                    out.push('\\');
                }
                out.push(c);
            }
        }
    }
}

/// A type as GraphQL writes it: `Int!`, `[String]`, a custom scalar by its
/// name (its subgraph left out).
pub(crate) fn type_name(type_reference: &QualifiedTypeReference) -> String {
    let mut name = match &type_reference.underlying_type {
        QualifiedBaseType::List(inner) => format!("[{}]", type_name(inner)),
        QualifiedBaseType::Named(QualifiedTypeName::Inbuilt(inbuilt)) => match inbuilt {
            InbuiltType::ID => "ID",
            InbuiltType::Int => "Int",
            InbuiltType::Float => "Float",
            InbuiltType::Boolean => "Boolean",
            InbuiltType::String => "String",
        }
        .to_owned(),
        QualifiedBaseType::Named(QualifiedTypeName::Custom(name)) => name.name.to_string(),
    };
    if !type_reference.nullable {
        name.push('!');
    }
    name
}

/// A `resources/read` result: the one text content of `uri`.
fn read_result(settings: &McpSettings, uri: &str, text: &str) -> Prebuilt {
    let mut contents = Vec::with_capacity(text.len() + uri.len() + 64);
    contents.push(b'[');
    let mut object = Object::new(&mut contents);
    object.str("uri", uri);
    object.str("mimeType", MIME_TYPE);
    object.str("text", text);
    object.end();
    contents.push(b']');
    Prebuilt::result(&[("contents", contents)], settings)
}

/// One `resources/list` entry.
fn write_entry(
    out: &mut Vec<u8>,
    uri: &str,
    name: &str,
    title: &str,
    description: &str,
    size: usize,
) {
    let mut object = Object::new(out);
    object.str("uri", uri);
    object.str("name", name);
    object.str("title", title);
    object.str("description", description);
    object.str("mimeType", MIME_TYPE);
    object
        .key("size")
        .extend_from_slice(size.to_string().as_bytes());
    object.end();
}

/// `resources/read` results by URI, hashed eight bytes at a time (FxHash's
/// mixing) rather than with the default SipHash: a lookup is on the request
/// path, and the keys are the catalog's own URIs, built from the metadata, so a
/// request can only choose what it looks up, not what collides.
pub(crate) type ResourceMap = HashMap<Box<str>, Prebuilt, BuildHasherDefault<UriHasher>>;

#[derive(Default)]
pub(crate) struct UriHasher(u64);

impl UriHasher {
    const K: u64 = 0x517c_c1b7_2722_0a95;

    fn add(&mut self, word: u64) {
        self.0 = (self.0.rotate_left(5) ^ word).wrapping_mul(Self::K);
    }
}

impl Hasher for UriHasher {
    fn write(&mut self, bytes: &[u8]) {
        let mut chunks = bytes.chunks_exact(8);
        for chunk in &mut chunks {
            self.add(u64::from_le_bytes(chunk.try_into().expect("eight bytes")));
        }
        let mut last = [0u8; 8];
        let rest = chunks.remainder();
        last[..rest.len()].copy_from_slice(rest);
        self.add(u64::from_le_bytes(last) ^ ((rest.len() as u64) << 56));
    }

    fn write_u8(&mut self, byte: u8) {
        self.add(u64::from(byte));
    }

    fn finish(&self) -> u64 {
        self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cell_is_one_line_with_pipes_escaped() {
        let mut out = String::new();
        cell(&mut out, "  a | b\nc\r\n\td ");
        assert_eq!(out, r"a \| b c d");
    }

    #[test]
    fn the_phase_4_places_are_written_when_filled() {
        let mut out = String::new();
        write_context(&mut out, &CardContext::default());
        assert_eq!(out, "", "nothing in phase 2");
        write_context(
            &mut out,
            &CardContext {
                agent_context: Some(" Albums are released records. "),
                guardrails: vec!["Filter on `ArtistId`."],
                glossary: vec![("LP", "A long-playing record.")],
            },
        );
        assert_eq!(
            out,
            "- Filter on `ArtistId`.\n\n## Context\n\nAlbums are released records.\n\n## Glossary\n\n- **LP**: A long-playing record.\n"
        );
    }

    #[test]
    fn one_line_is_the_first_line_cut() {
        assert_eq!(one_line("\n First line.\nSecond.", 400), "First line.");
        assert_eq!(one_line("Ålbüms", 3), "Ålb");
        assert_eq!(one_line("", 3), "");
    }
}
