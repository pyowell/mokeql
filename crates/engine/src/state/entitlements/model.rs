//! One fixed, read-only NDC query. No request session, forwarded headers,
//! application plugins, result store or coalescing flights.
use super::{
    Denied, EntitlementResolver, InbuiltType, Limits, Lookup, Mapping, Provider, Resolution, Value,
    map_rows,
};
use anyhow::{Context as _, Result, ensure};
use execute::ndc::NdcQueryRequest;
use lang_graphql::ast::common::OperationType;
use metadata_resolve::{
    Metadata, QualifiedBaseType, QualifiedTypeName, QualifiedTypeReference, TypeMapping,
};
use mokeql_metadata::entitlements::Model;
use plan_types::{
    Argument, ComparisonTarget, ComparisonValue, Field, FieldsSelection, LocalFieldComparison,
    NdcFieldAlias, QueryExecutionPlan, QueryNode, ResolvedFilterExpression, VariableName,
};
use std::{collections::BTreeMap, time::Duration};

pub(super) struct Database {
    issuer: String,
    client: reqwest::Client,
    url: reqwest::Url,
    headers: reqwest::header::HeaderMap,
    plan: QueryExecutionPlan,
    subject_field: String,
    mapping: Vec<Mapping>,
    limits: Limits,
    timeout: Duration,
}

fn scalar(field: &QualifiedTypeReference) -> Result<InbuiltType> {
    let QualifiedBaseType::Named(QualifiedTypeName::Inbuilt(kind)) = &field.underlying_type else {
        anyhow::bail!("expected a built-in scalar for entitlement lookup")
    };
    Ok(*kind)
}

impl Database {
    pub(super) fn new(
        metadata: &Metadata,
        binding: &Model,
        issuer: String,
        provider: &Provider,
        limits: Limits,
    ) -> Result<Self> {
        let (plan, subject_field) = Self::plan(metadata, binding, &provider.mapping)?;
        let connector = &plan.data_connector;
        let version = connector.capabilities.supported_ndc_version;
        let mut url = connector.url.get_url(OperationType::Query).clone();
        ensure!(
            matches!(url.scheme(), "http" | "https")
                && url.username().is_empty()
                && url.password().is_none(),
            "invalid entitlement connector read URL"
        );
        url.path_segments_mut()
            .map_err(|()| anyhow::anyhow!("invalid entitlement connector URL"))?
            .pop_if_empty()
            .push("query");
        let mut headers =
            execute::ndc::append_request_context_headers(&connector.headers.0, None, connector)
                .map_err(|_| anyhow::anyhow!("invalid entitlement connector headers"))?
                .into_owned();
        headers.insert(
            ndc_models::VERSION_HEADER_NAME,
            reqwest::header::HeaderValue::from_static(match version {
                metadata_resolve::NdcVersion::V01 => "0.1.0",
                metadata_resolve::NdcVersion::V02 => "0.2.0",
            }),
        );
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|_| anyhow::anyhow!("cannot prepare entitlement client"))?;
        Ok(Self {
            issuer,
            client,
            url,
            headers,
            plan,
            subject_field,
            mapping: provider.mapping.clone(),
            limits,
            timeout: Duration::from_millis(provider.timeout_ms.into()),
        })
    }

    fn plan(
        metadata: &Metadata,
        binding: &Model,
        mapping: &[Mapping],
    ) -> Result<(QueryExecutionPlan, String)> {
        let model = &metadata
            .models
            .iter()
            .find(|(key, _)| format!("{}:{}", key.subgraph, key.name) == binding.name)
            .context("unknown qualified entitlement model")?
            .1
            .model;
        let source = model
            .source
            .as_ref()
            .context("entitlement model requires a connector")?;
        ensure!(
            source.data_connector_link_argument_presets.is_empty(),
            "entitlement model cannot use connector argument presets"
        );
        let connector = &source.data_connector;
        let TypeMapping::Object { field_mappings, .. } = source
            .type_mappings
            .get(&model.data_type)
            .context("missing entitlement type mapping")?;
        let column = |field: &str| {
            let (key, definition) = model
                .type_fields
                .iter()
                .find(|(k, _)| k.as_str() == field)
                .context("unknown entitlement field")?;
            ensure!(
                definition.field_arguments.is_empty(),
                "entitlement fields cannot require arguments"
            );
            Ok::<_, anyhow::Error>((
                scalar(&definition.field_type)?,
                field_mappings
                    .get(key)
                    .context("unmapped entitlement field")?,
            ))
        };
        let project = |column| Field::Column {
            column,
            fields: None,
            arguments: BTreeMap::new(),
        };
        let mut fields = FieldsSelection {
            fields: mapping
                .iter()
                .map(|item| {
                    let (kind, field) = column(&item.field)?;
                    ensure!(
                        kind == item.scalar,
                        "entitlement mapping type does not match model field"
                    );
                    Ok::<_, anyhow::Error>((
                        NdcFieldAlias::new(&item.field),
                        project(field.column.clone()),
                    ))
                })
                .collect::<Result<_>>()?,
        };
        // An argument-bound model must also expose its key under the
        // argument's model name. Use the same projection for both forms.
        let subject_field = binding
            .user_id_field
            .as_ref()
            .or(binding.argument.as_ref())
            .context("missing entitlement subject field")?;
        let (kind, field) = column(subject_field)?;
        ensure!(
            matches!(kind, InbuiltType::String | InbuiltType::ID),
            "expected a string user ID field"
        );
        fields.fields.insert(
            NdcFieldAlias::new(subject_field),
            project(field.column.clone()),
        );
        let version = connector.capabilities.supported_ndc_version;
        let variable = VariableName("subject".into());
        let mut arguments = BTreeMap::new();
        let predicate = if binding.user_id_field.is_some() {
            ensure!(
                source.source_arguments.is_empty() && model.arguments.is_empty(),
                "entitlement filter requires a model without arguments"
            );
            let operator = field
                .comparison_operators
                .as_ref()
                .and_then(|ops| ops.get_eq_operator(version))
                .context("user ID field requires equality")?;
            Some(ResolvedFilterExpression::LocalFieldComparison(
                LocalFieldComparison::BinaryComparison {
                    column: ComparisonTarget::Column {
                        name: field.column.clone(),
                        field_path: vec![],
                    },
                    operator: operator.clone(),
                    value: ComparisonValue::Variable { name: variable },
                },
            ))
        } else {
            let (key, info) = model
                .arguments
                .iter()
                .find(|(k, _)| Some(k.as_str()) == binding.argument.as_deref())
                .context("unknown entitlement model argument")?;
            ensure!(
                model.arguments.len() == 1
                    && source.source_arguments.len() == 1
                    && matches!(
                        scalar(&info.argument_type)?,
                        InbuiltType::String | InbuiltType::ID
                    ),
                "expected a single string user ID argument"
            );
            let arg = source
                .argument_mappings
                .get(key)
                .context("unmapped entitlement argument")?;
            arguments.insert(arg.clone(), Argument::Variable { name: variable });
            None
        };
        let plan = QueryExecutionPlan {
            query_node: QueryNode {
                limit: None,
                offset: None,
                order_by: None,
                predicate,
                aggregates: None,
                fields: Some(fields),
                group_by: None,
            },
            collection: source.collection.clone(),
            arguments,
            collection_relationships: BTreeMap::new(),
            variables: None,
            data_connector: connector.clone(),
        };
        Ok((plan, subject_field.clone()))
    }

    fn request(&self, subject: &str) -> Result<reqwest::RequestBuilder, Denied> {
        let mut plan = self.plan.clone();
        let value = Value::String(subject.to_owned());
        if plan.data_connector.capabilities.supports_query_variables {
            plan.variables = Some(vec![[(VariableName("subject".into()), value)].into()]);
        } else if let Some(ResolvedFilterExpression::LocalFieldComparison(
            LocalFieldComparison::BinaryComparison { value: binding, .. },
        )) = &mut plan.query_node.predicate
        {
            *binding = ComparisonValue::Scalar { value };
        } else {
            *plan.arguments.values_mut().next().ok_or(Denied::Invalid)? =
                Argument::Literal { value };
        }
        let request = self
            .client
            .post(self.url.clone())
            .headers(self.headers.clone());
        Ok(
            match execute::make_ndc_query_request(plan).map_err(|_| Denied::Invalid)? {
                NdcQueryRequest::V01(body) => request.json(&body),
                NdcQueryRequest::V02(body) => request.json(&body),
            },
        )
    }

    async fn read(&self, subject: &str) -> Result<super::Variables, Denied> {
        let mut response = self
            .request(subject)?
            .send()
            .await
            .map_err(|_| Denied::Unavailable)?;
        if response.status() != reqwest::StatusCode::OK {
            return Err(Denied::Unavailable);
        }
        // Separate wire budget for aliases, JSON escapes and row envelopes.
        let bound = self.limits.bytes.saturating_mul(16).max(65536);
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| Denied::Unavailable)? {
            if chunk.len() > bound - bytes.len() {
                return Err(Denied::TooLarge);
            }
            bytes.extend_from_slice(&chunk);
        }
        let json = mokeql_metadata::entitlements::source_json(&bytes).ok_or(Denied::Malformed)?;
        let [set] = json.as_array().ok_or(Denied::Malformed)?.as_slice() else {
            return Err(Denied::Malformed);
        };
        let fields = set.as_object().ok_or(Denied::Malformed)?;
        if fields.iter().any(|(name, value)| {
            name != "rows" && !(matches!(name.as_str(), "aggregates" | "groups") && value.is_null())
        }) {
            return Err(Denied::Malformed);
        }
        let rows = set
            .get("rows")
            .ok_or(Denied::Missing)?
            .as_array()
            .ok_or(Denied::Malformed)?;
        // Connector equality may fold case, accents or trailing spaces.
        // Never keep a partial set of grants from a mixed response.
        if rows
            .iter()
            .any(|row| row.get(&self.subject_field).and_then(Value::as_str) != Some(subject))
        {
            return Err(Denied::Invalid);
        }
        map_rows(&self.mapping, rows, self.limits)
    }
}

impl EntitlementResolver for Database {
    fn resolve<'a>(&'a self, lookup: Lookup<'a>) -> Resolution<'a> {
        Box::pin(async move {
            if lookup.principal.issuer() != self.issuer {
                return Err(Denied::Invalid);
            }
            tokio::time::timeout(self.timeout, self.read(lookup.principal.subject()))
                .await
                .map_err(|_| Denied::Timeout)?
        })
    }
}
