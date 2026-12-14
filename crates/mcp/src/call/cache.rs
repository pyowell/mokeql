//! Only planned reads with complete model coverage can cross the result-cache seam.
use super::{
    Decoded, EngineContext, Era, Queries, Session, execute_write, forwarded_headers, plan_call,
    query_parts,
};
use crate::handle::{Request, cached_response, json_response};
use crate::tools::CompiledTool;
use axum::response::Response;
use bytes::Bytes;
use http::{HeaderMap, StatusCode};
use indexmap::{Equivalent, IndexMap};
use metadata_resolve::{Metadata, Qualified};
use mokeql_cache::{Bypass, Cache, Counters, Key, Loaded, ModelQuota, Policy};
use open_dds::{
    data_connector::{CollectionName, DataConnectorName},
    identifier::SubgraphName,
    models::ModelName,
    permissions::Role,
    query::{Query, QueryRequest},
};
use plan_types::{
    JoinLocations, JoinNode, PredicateQueryTrees, QueryExecutionPlan, QueryExecutionTree,
    RemoteJoinType,
};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

type Model = Qualified<ModelName>;
type Connector = Qualified<DataConnectorName>;

// Same field order and derived hash as Qualified<ModelName>. A compact
// request already owns both names and an uncovered root needs no allocation.
#[derive(Hash)]
struct Root<'a>(&'a SubgraphName, &'a ModelName);

impl Equivalent<Model> for Root<'_> {
    fn equivalent(&self, model: &Model) -> bool {
        self.0 == &model.subgraph && self.1 == &model.name
    }
}

/// All maps are bounded by the catalog's models, sources and roles.
/// The store and this identity retire with the catalog on reload.
pub struct Runtime {
    generation: u64,
    metadata: Arc<Metadata>,
    policies: IndexMap<Model, Policy>,
    headers: BTreeSet<String>,
    collections: BTreeMap<Connector, BTreeMap<CollectionName, Option<Model>>>,
    counters: BTreeMap<Role, BTreeMap<Model, Arc<Counters>>>,
    cache: Cache,
}

impl std::fmt::Debug for Runtime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Runtime")
            .field("generation", &self.generation)
            .field("cache", &self.cache)
            .finish_non_exhaustive()
    }
}

// OpenDD uses ordered maps for both projections and arguments. Sort input
// maps only on actual targets. A projection can itself have an alias named
// "arguments", whose position must be preserved.
fn canonical_inputs(value: &mut serde_json::Value) {
    use serde_json::Value;
    match value {
        Value::Object(fields) => {
            if ["modelName", "fieldName", "relationshipName"]
                .iter()
                .any(|name| fields.get(*name).is_some_and(Value::is_string))
                && let Some(args) = fields.get_mut("arguments")
            {
                args.sort_all_objects();
            }
            fields.values_mut().for_each(canonical_inputs);
            // A per-model decoder expands a where object into a conjunction
            // in input order. The original arguments still distinguish any
            // arrays explicitly ordered by the caller.
            if let Some(Value::Array(terms)) = fields.get_mut("and") {
                terms.sort_by_cached_key(Value::to_string);
            }
        }
        Value::Array(items) => items.iter_mut().for_each(canonical_inputs),
        _ => {}
    }
}

impl Runtime {
    pub(crate) fn new(
        metadata: &Arc<Metadata>,
        policies: impl IntoIterator<Item = (Model, Policy)>,
    ) -> Option<Arc<Self>> {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let mut policies: IndexMap<_, _> = policies.into_iter().collect();
        if policies.is_empty() {
            return None;
        }
        let mut collections = BTreeMap::<Connector, BTreeMap<CollectionName, Option<Model>>>::new();
        for (name, model) in &metadata.models {
            let Some(source) = &model.model.source else {
                continue;
            };
            let connector = &source.data_connector.name;
            // A join plan identifies a collection, not the model that exposed it.
            // If more than one model maps to it, decline the ambiguous join.
            collections
                .entry(connector.clone())
                .or_default()
                .entry(source.collection.clone())
                .and_modify(|slot| *slot = None)
                .or_insert_with(|| Some(name.clone()));
            if let Some(policy) = policies.get_mut(name) {
                if let Some(hook) = metadata
                    .plugin_configs
                    .pre_ndc_request_plugins
                    .get(connector)
                    && let Some(names) = &hook.config.request.forward_headers
                {
                    policy
                        .headers
                        .extend(names.iter().map(|n| n.to_ascii_lowercase()));
                }
                for preset in source.data_connector_link_argument_presets.values() {
                    policy.headers.extend(
                        preset
                            .http_headers
                            .forward
                            .iter()
                            .map(|name| name.0.to_string()),
                    );
                }
            }
        }
        let quotas: Vec<_> = policies
            .keys()
            .map(|m| (m, ModelQuota::default()))
            .collect();
        let counters = metadata
            .roles
            .iter()
            .map(|role| {
                (
                    role.clone(),
                    quotas
                        .iter()
                        .map(|(model, quota)| ((*model).clone(), quota.counters()))
                        .collect(),
                )
            })
            .collect();
        let headers = policies
            .values()
            .flat_map(|p| p.headers.iter().cloned())
            .collect();
        Some(Arc::new(Self {
            headers,
            generation: NEXT.fetch_add(1, Ordering::Relaxed),
            metadata: metadata.clone(),
            policies,
            collections,
            counters,
            cache: Cache::default(),
        }))
    }

    /// Frontends sharing this store must namespace their operation keys.
    pub fn store(&self) -> (&Cache, u64) {
        (&self.cache, self.generation)
    }

    /// A frontend probing before planning must partition by every possible
    /// forwarded header. Only the actual plan decides which must be present.
    pub fn header_names(&self) -> impl Iterator<Item = &str> {
        self.headers.iter().map(String::as_str)
    }

    pub fn covers(&self, metadata: &Metadata, model: &Model) -> bool {
        std::ptr::eq(metadata, self.metadata.as_ref()) && self.policies.contains_key(model)
    }

    /// Apply the same relationship, predicate and quota rules to a plan
    /// produced by another frontend. The caller must exclude commands.
    pub fn query_policy<'a>(
        &self,
        metadata: &Metadata,
        role: &Role,
        models: impl IntoIterator<Item = &'a Model>,
        trees: impl IntoIterator<Item = &'a QueryExecutionTree>,
    ) -> Option<(Policy, Vec<Arc<Counters>>)> {
        if !std::ptr::eq(metadata, self.metadata.as_ref()) {
            return None;
        }
        let mut coverage = Coverage {
            runtime: self,
            models: BTreeSet::new(),
        };
        for model in models {
            coverage
                .models
                .insert(self.policies.get_key_value(model)?.0);
        }
        coverage.resolve_trees(trees, role)
    }

    pub(crate) fn write_metrics(&self, output: &mut String) {
        self.write_prometheus(output, false);
    }

    /// Enable role labels only when access to the metrics route is restricted.
    pub fn write_prometheus(&self, output: &mut String, role_labels: bool) {
        let rows = self.counters.iter().flat_map(|(role, models)| {
            models.iter().map(move |(model, counters)| {
                (
                    format!("{}.{}", model.subgraph, model.name),
                    role.0.as_str(),
                    counters.as_ref(),
                )
            })
        });
        mokeql_cache::write_result_cache_metrics(output, role_labels, rows);
    }

    // Check a per-model tool by borrowed name before allocating the cache
    // future or a model set. Compact tools name their roots in the request.
    pub(crate) fn roots(&self, tool: &CompiledTool, call: &Decoded) -> Option<Coverage<'_>> {
        let mut models = BTreeSet::new();
        let target = match tool {
            CompiledTool::Query(model) | CompiledTool::GetByKey(model, _) => &model.tables.target,
            CompiledTool::Aggregate(aggregate) => &aggregate.model.tables.target,
            CompiledTool::CompactQuery(_) => {
                let QueryRequest::V1(op) = query_parts(call).0;
                let roots = op.queries.values().map(|root| {
                    let target = match root {
                        Query::Model(q) => &q.target,
                        Query::ModelAggregate(q) => &q.target,
                        Query::ModelGroups(q) => &q.target,
                        Query::Command(_) => return None,
                    };
                    self.policies
                        .get_key_value(&Root(&target.subgraph, &target.model_name))
                        .map(|(model, _)| model)
                });
                if roots.clone().any(|root| root.is_none()) {
                    return None;
                }
                models.extend(roots.flatten());
                return Some(Coverage {
                    runtime: self,
                    models,
                });
            }
            _ => return None,
        };
        models.insert(self.policies.get_key_value(target)?.0);
        Some(Coverage {
            runtime: self,
            models,
        })
    }
}

pub(crate) struct Coverage<'a> {
    runtime: &'a Runtime,
    models: BTreeSet<&'a Model>,
}

impl Coverage<'_> {
    pub(crate) async fn answer(
        self,
        engine: EngineContext<'_>,
        session: &Session,
        headers: &HeaderMap,
        request: &Request<'_>,
        call: &Arc<Decoded>,
        row_bytes: usize,
        era: Era,
    ) -> Option<Response> {
        let runtime = self.runtime;
        if !std::ptr::eq(engine.metadata, runtime.metadata.as_ref()) {
            return None;
        }
        let (query, outputs) = query_parts(call);
        let forwarded = forwarded_headers(headers);
        let queries = match plan_call(engine, session, &forwarded, query) {
            Ok(queries) => queries,
            Err(e) => {
                return Some(json_response(
                    StatusCode::OK,
                    super::error_result(request.id, &e.message(engine.expose_internal_errors), era),
                    None,
                ));
            }
        };
        let Some((policy, counters)) = self.resolve(&queries, &session.role) else {
            let body = execute_write(
                engine,
                session,
                &forwarded,
                queries,
                &outputs,
                row_bytes,
                era,
                Some(request.id),
            )
            .await
            .unwrap_or_else(|e| {
                super::error_result(request.id, &e.message(engine.expose_internal_errors), era)
            });
            return Some(json_response(StatusCode::OK, body, None));
        };
        let key = if session.role.0 == "admin"
            && headers.get_all("cache-control").iter().any(|v| {
                v.to_str().is_ok_and(|s| {
                    s.split(',')
                        .any(|token| token.trim().eq_ignore_ascii_case("no-cache"))
                })
            }) {
            Err(Bypass::NoCache)
        } else if let Some(flights) = &engine.http_context.ndc_flights {
            // Preserve output order in the decoded query. Also distinguish source
            // operators with identical untagged OpenDD JSON (ADR 0015).
            (|| {
                let mut body: serde_json::Value =
                    serde_json::from_slice(request.body).map_err(|_| Bypass::InvalidKey)?;
                let mut args = body["params"]["arguments"].take();
                if args.is_null() {
                    args = serde_json::json!({});
                }
                let mut decoded = serde_json::to_value(query).map_err(|_| Bypass::InvalidKey)?;
                canonical_inputs(&mut decoded);
                let operation = serde_json::to_string(&(
                    "mcp",
                    era == Era::Modern,
                    &request.params.name,
                    decoded,
                ))
                .map_err(|_| Bypass::InvalidKey)?;
                Key::new(
                    runtime.generation,
                    flights.epoch(),
                    &operation,
                    &args,
                    &session.role.0,
                    &session.variables.result_key(),
                    policy.headers.iter().map(String::as_str),
                    &forwarded,
                )
            })()
        } else {
            Err(Bypass::NoEpoch)
        };
        let reply = runtime
            .cache
            .resolve(key, &policy, counters, || {
                let metadata = runtime.metadata.clone();
                let http_context = engine.http_context.clone();
                let expose_internal_errors = engine.expose_internal_errors;
                let call = call.clone();
                let session = session.clone();
                async move {
                    let engine = EngineContext {
                        metadata: &metadata,
                        http_context: &http_context,
                        expose_internal_errors,
                    };
                    let (_, outputs) = query_parts(&call);
                    match execute_write(
                        engine, &session, &forwarded, queries, &outputs, row_bytes, era, None,
                    )
                    .await
                    {
                        Ok(body) => Loaded::Complete(Bytes::from(body.into_boxed_slice())),
                        Err(error) => Loaded::Uncacheable(
                            if matches!(error, super::CallError::Write(_)) {
                                Bypass::Partial
                            } else {
                                Bypass::Error
                            },
                            Bytes::from(error.message(expose_internal_errors)),
                        ),
                    }
                }
            })
            .await;
        Some(cached_response(request.id, era, reply))
    }

    fn resolve(self, queries: &Queries, role: &Role) -> Option<(Policy, Vec<Arc<Counters>>)> {
        self.resolve_trees(queries.values(), role)
    }

    fn resolve_trees<'a>(
        mut self,
        trees: impl IntoIterator<Item = &'a QueryExecutionTree>,
        role: &Role,
    ) -> Option<(Policy, Vec<Arc<Counters>>)> {
        for tree in trees {
            self.tree(tree)?;
        }
        let counters = self.runtime.counters.get(role)?;
        let mut all = Vec::with_capacity(self.models.len());
        let mut policy = None::<Policy>;
        for model in self.models {
            let next = self.runtime.policies.get(model)?;
            all.push(counters.get(model)?.clone());
            if let Some(p) = &mut policy {
                p.ttl = p.ttl.min(next.ttl);
                p.ttl_jitter_percent = p.ttl_jitter_percent.max(next.ttl_jitter_percent);
                p.max_entry_bytes = p.max_entry_bytes.min(next.max_entry_bytes);
                p.coalesce &= next.coalesce;
                p.headers.extend(next.headers.iter().cloned());
            } else {
                policy = Some(next.clone());
            }
        }
        Some((policy?, all))
    }

    fn tree(&mut self, tree: &QueryExecutionTree) -> Option<()> {
        self.local(&tree.query_execution_plan)?;
        self.predicates(&tree.remote_predicates)?;
        self.joins(&tree.remote_join_executions)
    }

    fn predicates(&mut self, predicates: &PredicateQueryTrees) -> Option<()> {
        for predicate in predicates.0.values() {
            let (model, _) = self
                .runtime
                .policies
                .get_key_value(&predicate.target_model_name)?;
            self.models.insert(model);
            self.tree(&predicate.query)?;
            self.predicates(&predicate.children)?;
        }
        Some(())
    }

    fn joins(&mut self, joins: &JoinLocations) -> Option<()> {
        for location in joins.locations.values() {
            if let JoinNode::Remote(join) = &location.join_node {
                if join.remote_join_type == RemoteJoinType::ToCommand {
                    return None;
                }
                let target = &join.target_ndc_execution;
                if join.target_data_connector.name != target.data_connector.name {
                    return None;
                }
                self.collection(&join.target_data_connector.name, &target.collection)?;
                self.local(target)?;
            }
            self.joins(&location.rest)?;
        }
        Some(())
    }

    fn local(&mut self, plan: &QueryExecutionPlan) -> Option<()> {
        for relation in plan.collection_relationships.values() {
            self.collection(&plan.data_connector.name, &relation.target_collection)?;
        }
        Some(())
    }

    fn collection(&mut self, connector: &Connector, collection: &CollectionName) -> Option<()> {
        self.models.insert(
            self.runtime
                .collections
                .get(connector)?
                .get(collection)?
                .as_ref()?,
        );
        Some(())
    }
}

#[cfg(test)]
mod tests {
    use super::{HeaderMap, Key, Session};
    use serde_json::json;

    #[test]
    fn session_keys_keep_role_and_typed_values() {
        let key = |role: &str, variables: serde_json::Value| {
            let session: Session = serde_json::from_value(json!({
                "role": role, "variables": variables
            }))
            .unwrap();
            Key::new(
                1,
                0,
                "query",
                &json!({}),
                &session.role.0,
                &session.variables,
                [],
                &HeaderMap::new(),
            )
            .unwrap()
        };
        let variables = json!({"x-mokeql-a":{"Parsed":"1"},"x-mokeql-b":{"Unparsed":"2"}});
        let a = key("reader", variables.clone());
        assert_ne!(a, key("admin", variables));
        assert_ne!(
            a,
            key(
                "reader",
                json!({"x-mokeql-a":{"Unparsed":"1"},"x-mokeql-b":{"Unparsed":"2"}})
            )
        );
        assert_eq!(
            a,
            key(
                "reader",
                json!({"x-mokeql-b":{"Unparsed":"2"},"x-mokeql-a":{"Parsed":"1"}})
            )
        );
    }

    #[test]
    fn input_order_is_irrelevant_but_alias_order_is_observable() {
        let encode = |mut value| {
            super::canonical_inputs(&mut value);
            serde_json::to_string(&value).unwrap()
        };
        assert_eq!(
            encode(json!({"filter":{"and":[{"comparison":"a"},{"comparison":"b"}]}})),
            encode(json!({"filter":{"and":[{"comparison":"b"},{"comparison":"a"}]}}))
        );
        let a = encode(json!({"modelName":"M","arguments":{"x":1,"y":2},
            "selection":{"arguments":{"field":{}},"b":{"field":{}}}}));
        assert_eq!(
            a,
            encode(json!({"modelName":"M","arguments":{"y":2,"x":1},
            "selection":{"arguments":{"field":{}},"b":{"field":{}}}}))
        );
        assert_ne!(
            a,
            encode(json!({"modelName":"M","arguments":{"x":1,"y":2},
            "selection":{"b":{"field":{}},"arguments":{"field":{}}}}))
        );
    }
}
