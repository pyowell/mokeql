//! The static subset of one role's prompts. The manifest and the ordinary
//! resources/read index use the same URI and the same UTF-8 bytes.
use serde::Serialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

use super::RolePrompt;
use crate::cards::RoleResources;
use crate::catalog::Prebuilt;
use crate::settings::McpSettings;
use open_dds::permissions::Role;

pub(crate) const EXTENSION: &str = "io.modelcontextprotocol/skills";
const MIME_TYPE: &str = "text/markdown";

#[derive(Debug)]
pub(crate) struct RoleSkills {
    pub list: Prebuilt,
    /// Keyed by exact file URI, one per visible prompt with no required arguments.
    pub by_uri: BTreeMap<Box<str>, Prebuilt>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct File<'a> {
    uri: &'a str,
    mime_type: &'a str,
    text: &'a str,
}

impl RoleSkills {
    pub(super) fn build(
        role: &Role,
        settings: &McpSettings,
        resources: &mut RoleResources,
        allowed: &BTreeMap<Box<str>, RolePrompt>,
    ) -> Option<Self> {
        let mut eligible = allowed
            .iter()
            .filter(|(_, prompt)| !prompt.template.arguments.values().any(|arg| arg.required))
            .peekable();
        eligible.peek()?;

        let result = |key, bytes| Prebuilt::scoped_result(&[(key, bytes)], settings, Some(role));
        let mut manifests = Vec::new();
        let mut by_uri = BTreeMap::new();
        for (name, prompt) in eligible {
            let uri = format!("skill://{name}/SKILL.md");
            let text = &prompt.template.text;
            let size = text.len();
            let digest = format!("sha256:{:x}", Sha256::digest(text.as_bytes()));
            let manifest = json!({
                "uri": uri,
                "frontmatter": {"name": name, "description": prompt.description},
                "resources": [{"uri": uri, "size": size, "digest": digest}]
            });
            let bytes = serde_json::to_vec(&manifest).expect("skill manifest serializes");
            by_uri.insert(Box::from(uri.as_str()), result("skill", bytes));
            manifests.push(manifest);

            let file = File {
                uri: &uri,
                mime_type: MIME_TYPE,
                text,
            };
            let bytes = serde_json::to_vec(&[file]).expect("skill file serializes");
            resources.add_skill_file(name, prompt, uri, result("contents", bytes));
        }
        let bytes = serde_json::to_vec(&manifests).expect("skill manifests serialize");
        Some(Self {
            list: result("skills", bytes),
            by_uri,
        })
    }
}

impl RoleResources {
    /// Extend both indexes without reparsing the serialized model catalog.
    fn add_skill_file(&mut self, name: &str, prompt: &RolePrompt, uri: String, read: Prebuilt) {
        assert_eq!(self.list.pop(), Some(b']'));
        if self.list.len() > 1 {
            self.list.push(b',');
        }
        serde_json::to_writer(
            &mut self.list,
            &json!({
                "uri": uri,
                "name": name,
                "description": prompt.description,
                "mimeType": MIME_TYPE,
                "size": prompt.template.text.len()
            }),
        )
        .expect("skill descriptor serializes");
        self.list.push(b']');
        self.read.insert(uri.into_boxed_str(), read);
    }
}
