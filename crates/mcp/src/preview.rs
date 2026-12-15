//! Read the immutable catalog only. No tool decoding, dispatch or validators.
use crate::{Catalog, catalog::RoleCatalog, tools::CompiledTool};
use open_dds::permissions::Role;
use serde_json::{Value, json, value::RawValue};

fn same_read(left: &CompiledTool, right: &CompiledTool) -> bool {
    use CompiledTool as Tool;
    match (left, right) {
        (Tool::Query(a), Tool::Query(b)) => a.tables.target == b.tables.target,
        (Tool::GetByKey(a, i), Tool::GetByKey(b, j)) => {
            i == j && a.tables.target == b.tables.target
        }
        (Tool::Aggregate(a), Tool::Aggregate(b)) => a.model.tables.target == b.model.tables.target,
        (Tool::DescribeModel(a), Tool::DescribeModel(b)) => a.cards.keys().eq(b.cards.keys()),
        (Tool::ListModels(_), Tool::ListModels(_))
        | (Tool::CompactQuery(_), Tool::CompactQuery(_)) => true,
        _ => false,
    }
}

// Borrow the prebuilt definitions so a small intersection of two large
// catalogs does not require materializing two complete JSON trees.
fn definitions(role: &RoleCatalog) -> Option<Vec<&RawValue>> {
    #[derive(serde::Deserialize)]
    struct List<'a> {
        #[serde(borrow)]
        tools: Vec<&'a RawValue>,
    }
    serde_json::from_slice::<List>(&role.tools_list.body)
        .ok()
        .map(|list| list.tools)
}

impl Catalog {
    /// Compare the complete emitted definitions, including nested enums and descriptions.
    /// Never echo the role's original list envelope or its cache lifetime.
    pub fn preview_tools(
        &self,
        operator: &Role,
        target: &Role,
        modern: bool,
        mut budget: usize,
    ) -> Option<Value> {
        let left = self.role(operator);
        let right = self.role(target);
        let other = definitions(right)?;
        let entries = definitions(left)?;
        if left.tools.len() != entries.len() || right.tools.len() != other.len() {
            return None;
        }
        let mut tools = Vec::new();
        // RoleTools::push appends to the definition list and index together.
        for ((name, tool), definition) in left.tools.iter().zip(entries) {
            let Some((index, _, peer)) = right.tools.get_full(name) else {
                continue;
            };
            if same_read(tool, peer) && definition.get() == other[index].get() {
                budget = budget.checked_sub(definition.get().len())?;
                let value: Value = serde_json::from_str(definition.get()).ok()?;
                if value["name"].as_str() != Some(name.as_ref()) {
                    return None;
                }
                tools.push(value);
            }
        }
        let mut result = json!({});
        result["tools"] = Value::Array(tools);
        if modern {
            result["resultType"] = json!("complete");
            result["ttlMs"] = json!(0);
            result["cacheScope"] = json!("private");
            result["_meta"] =
                json!({"io.modelcontextprotocol/serverInfo":crate::catalog::server_info()});
        }
        Some(result)
    }

    /// A scalar preview supplies no client filter. A required filter therefore denies.
    pub fn preview_limit(
        &self,
        role: &Role,
        model: &metadata_resolve::Qualified<open_dds::models::ModelName>,
    ) -> Option<u32> {
        let limits = self.role(role).tools.values().find_map(|tool| match tool {
            CompiledTool::Query(query) if &query.tables.target == model => {
                Some(&query.tables.limits)
            }
            CompiledTool::CompactQuery(query) => query.models.get(model).map(|m| m.limits.as_ref()),
            _ => None,
        })?;
        limits
            .required_filters
            .is_empty()
            .then_some(limits.default_limit.min(limits.max_limit))
    }
}
