//! Synthetic OpenDD supergraphs for MokeQL's benchmarks
//! (`docs/spec/14-benchmarking-plan.md`, "Generate large metadata").
//!
//! [`generate`] builds a supergraph of any [`Shape`] (a model count and a role
//! count) against the schema of the custom connector
//! (`crates/custom-connector`), so the engine can serve queries against it with
//! nothing but that connector running. [`PRESETS`] are the shapes the
//! benchmarks use: 50, 500 and 2,000 models, each with 1, 10 and 20 roles.
//!
//! Output is deterministic: the same shape and connector URL give the same
//! bytes, on any machine, in any run. Nothing reads the clock, the
//! environment or a random source, and JSON objects keep insertion order
//! (`serde_json`'s `preserve_order` feature, on in the workspace).
//!
//! # What a supergraph holds
//!
//! One subgraph, `default`, with one data connector link (`custom`). Models
//! alternate between two kinds over the connector's two collections: even
//! indexes are actor models over `actors`, odd indexes movie models over
//! `movies`. Model `i` has:
//!
//! - an object type with three fields, a boolean expression type and an
//!   order-by expression, a select-many and a select-unique root field, and a
//!   description on the model, its type and every field;
//! - relationships: an actor model has an object relationship `movie` to its
//!   neighbouring movie model and `crossMovie` to a movie model elsewhere in
//!   the graph; a movie model has an array relationship `actors` back to its
//!   neighbouring actor model. A one-model graph has no relationships;
//! - permissions for every role: `admin` (always the first role) sees every
//!   field and every row; `roleNN` sees every field (odd `NN` hide the
//!   string field) and the rows its row filter ([`RowFilter`]) allows. With
//!   [`Permissions::Heavy`] (the default) an actor model's filter crosses the
//!   `movie` relationship; with [`Permissions::Light`] every filter compares
//!   the model's own columns only.

use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use serde_json::{Value, json};

/// The connector URL the written files use unless told otherwise: the custom
/// connector of `docker-compose.yaml`.
pub const DEFAULT_CONNECTOR_URL: &str = "http://localhost:8102";

/// The model counts the benchmarks use.
pub const MODEL_COUNTS: [usize; 3] = [50, 500, 2_000];

/// The role counts the benchmarks use, each including `admin`.
pub const ROLE_COUNTS: [usize; 3] = [1, 10, 20];

/// Every benchmark shape: each of [`MODEL_COUNTS`] with each of
/// [`ROLE_COUNTS`], smallest first, with [`Permissions::Heavy`].
/// [`presets`] gives them with either permission shape.
pub const PRESETS: [Shape; 9] = [
    Shape::preset(50, 1),
    Shape::preset(50, 10),
    Shape::preset(50, 20),
    Shape::preset(500, 1),
    Shape::preset(500, 10),
    Shape::preset(500, 20),
    Shape::preset(2_000, 1),
    Shape::preset(2_000, 10),
    Shape::preset(2_000, 20),
];

/// [`PRESETS`] with `permissions`.
pub fn presets(permissions: Permissions) -> [Shape; 9] {
    PRESETS.map(|shape| shape.with_permissions(permissions))
}

/// The data connector link's name in every generated supergraph.
pub const DATA_CONNECTOR: &str = "custom";

/// The permission shape: which row filters the roles other than `admin` get.
/// Only the `ModelPermissions` objects differ between the two; models,
/// types, relationships and descriptions are the same.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Permissions {
    /// An actor model's row filter crosses its `movie` relationship (the
    /// actors whose movie id matches, or whose movie's rating does). The
    /// stress case, and the default (Paul, 2026-12-06): metadata resolve
    /// grows with the square of the role count on this shape.
    #[default]
    Heavy,
    /// Every row filter compares the model's own columns only, with no
    /// relationship crossing: an actor model shows the actors whose movie id
    /// matches. For everyday benchmarks of the larger presets: resolve grows
    /// about linearly with the role count and is several times faster than
    /// heavy on the 500- and 2,000-model presets with 10 and 20 roles
    /// (`docs/adr/0005/as-built/62-light-permission-shape.md`).
    Light,
}

impl Permissions {
    /// Both permission shapes, the default first.
    pub const ALL: [Self; 2] = [Self::Heavy, Self::Light];

    /// The name the `--permissions` flag takes: `heavy` or `light`.
    pub fn name(self) -> &'static str {
        match self {
            Self::Heavy => "heavy",
            Self::Light => "light",
        }
    }
}

impl fmt::Display for Permissions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// A permission shape name other than `heavy` or `light`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnknownPermissions(pub String);

impl fmt::Display for UnknownPermissions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "unknown permission shape {:?}: expected heavy or light",
            self.0
        )
    }
}

impl std::error::Error for UnknownPermissions {}

impl FromStr for Permissions {
    type Err = UnknownPermissions;

    fn from_str(name: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .into_iter()
            .find(|permissions| permissions.name() == name)
            .ok_or_else(|| UnknownPermissions(name.to_string()))
    }
}

/// How big a supergraph is, and its permission shape.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Shape {
    models: usize,
    roles: usize,
    permissions: Permissions,
}

/// Why a [`Shape`] was refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ShapeError {
    NoModels,
    NoRoles,
}

impl fmt::Display for ShapeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoModels => write!(f, "a supergraph needs at least one model"),
            Self::NoRoles => write!(f, "a supergraph needs at least one role (admin)"),
        }
    }
}

impl std::error::Error for ShapeError {}

impl Shape {
    /// A shape of `models` models and `roles` roles (`admin` included), with
    /// [`Permissions::Heavy`].
    pub fn new(models: usize, roles: usize) -> Result<Self, ShapeError> {
        if models == 0 {
            Err(ShapeError::NoModels)
        } else if roles == 0 {
            Err(ShapeError::NoRoles)
        } else {
            Ok(Self::preset(models, roles))
        }
    }

    const fn preset(models: usize, roles: usize) -> Self {
        Self {
            models,
            roles,
            permissions: Permissions::Heavy,
        }
    }

    /// The same shape with `permissions`.
    #[must_use]
    pub const fn with_permissions(self, permissions: Permissions) -> Self {
        Self {
            permissions,
            ..self
        }
    }

    pub fn models(&self) -> usize {
        self.models
    }

    pub fn roles(&self) -> usize {
        self.roles
    }

    pub fn permissions(&self) -> Permissions {
        self.permissions
    }

    /// A short name for the shape, e.g. `500m-10r`, or `500m-10r-light` with
    /// [`Permissions::Light`].
    pub fn id(&self) -> String {
        let suffix = match self.permissions {
            Permissions::Heavy => "",
            Permissions::Light => "-light",
        };
        format!("{}m-{}r{suffix}", self.models, self.roles)
    }

    /// The file a shape is written to, `supergraph-<id>.json` (see
    /// [`Shape::id`]), so both permission shapes can share a directory.
    pub fn file_name(&self) -> String {
        format!("supergraph-{}.json", self.id())
    }

    /// The role names, `admin` first, then `role01`, `role02`...
    pub fn role_names(&self) -> Vec<String> {
        (0..self.roles).map(role_name).collect()
    }
}

/// The name of role `index`: `admin` for 0, `roleNN` after.
pub fn role_name(index: usize) -> String {
    if index == 0 {
        "admin".to_string()
    } else {
        format!("role{index:02}")
    }
}

/// The literals in role `index`'s row filters; `None` for `admin`, which
/// sees every row.
///
/// With [`Permissions::Heavy`] an actor model shows a role the actors whose
/// `movieId` is `movie_id` or whose `movie` has a `rating` of `rating` (only
/// the first when the model has no `movie` relationship, in a one-model
/// graph); with [`Permissions::Light`], only the actors whose `movieId` is
/// `movie_id`. A movie model shows the movies whose `id` is `movie_id` or
/// whose `rating` is `rating`, in both. So every actor a role sees has a
/// movie the role also sees.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RowFilter {
    pub movie_id: u64,
    pub rating: u64,
}

impl RowFilter {
    pub fn for_role(index: usize) -> Option<Self> {
        let index = index as u64;
        (index > 0).then(|| Self {
            // The custom connector's movies have ids 1 to 5 and ratings 4
            // and 5, so every filter matches some rows.
            movie_id: (index - 1) % 5 + 1,
            rating: 4 + index % 2,
        })
    }
}

/// The two kinds of model, by the connector collection they read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModelKind {
    Actor,
    Movie,
}

/// The kind of model `index`: actors at even indexes, movies at odd.
pub fn model_kind(index: usize) -> ModelKind {
    if index.is_multiple_of(2) {
        ModelKind::Actor
    } else {
        ModelKind::Movie
    }
}

/// The select-many root field of model `index`, e.g. `actors0000`.
pub fn select_many_root_field(index: usize) -> String {
    format!("{}{index:04}", kind_info(model_kind(index)).root_prefix)
}

/// The supergraph of `shape`, its data connector link pointing at
/// `connector_url`.
pub fn generate(shape: &Shape, connector_url: &str) -> Value {
    let mut objects = vec![
        graphql_config(),
        data_connector_link(connector_url),
        scalar_boolean_expression("Int"),
        scalar_boolean_expression("String"),
    ];
    for index in 0..shape.models {
        model_objects(shape, index, &mut objects);
    }
    json!({
        "version": "v2",
        "flags": flags(),
        "subgraphs": [
            {
                "name": "default",
                "objects": objects,
            }
        ],
    })
}

/// [`generate`]'s supergraph as the bytes of a file: compact JSON and a
/// final newline.
pub fn to_bytes(shape: &Shape, connector_url: &str) -> Vec<u8> {
    let mut bytes = serde_json::to_vec(&generate(shape, connector_url))
        .expect("a serde_json::Value always serializes");
    bytes.push(b'\n');
    bytes
}

/// Writes `shape`'s supergraph to `dir` (created if missing) as
/// [`Shape::file_name`], returning the file's path.
pub fn write(dir: &Path, shape: &Shape, connector_url: &str) -> io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let path = dir.join(shape.file_name());
    std::fs::write(&path, to_bytes(shape, connector_url))?;
    Ok(path)
}

struct KindInfo {
    /// Object type name prefix, e.g. `Actor`.
    type_prefix: &'static str,
    /// Model name prefix, e.g. `Actors`.
    model_prefix: &'static str,
    /// Root field prefix, e.g. `actors`.
    root_prefix: &'static str,
    collection: &'static str,
    ndc_type: &'static str,
    noun: &'static str,
    /// (OpenDD field, type, connector column, description); the first is the
    /// key, the second is hidden from odd-numbered roles.
    fields: [(&'static str, &'static str, &'static str, &'static str); 3],
}

fn kind_info(kind: ModelKind) -> &'static KindInfo {
    const ACTOR: KindInfo = KindInfo {
        type_prefix: "Actor",
        model_prefix: "Actors",
        root_prefix: "actors",
        collection: "actors",
        ndc_type: "actor",
        noun: "actor",
        fields: [
            ("id", "Int!", "id", "The actor's primary key."),
            ("name", "String!", "name", "The actor's full name."),
            (
                "movieId",
                "Int!",
                "movie_id",
                "The id of the movie the actor is best known for.",
            ),
        ],
    };
    const MOVIE: KindInfo = KindInfo {
        type_prefix: "Movie",
        model_prefix: "Movies",
        root_prefix: "movies",
        collection: "movies",
        ndc_type: "movie",
        noun: "movie",
        fields: [
            ("id", "Int!", "id", "The movie's primary key."),
            ("title", "String!", "title", "The movie's title."),
            (
                "rating",
                "Int!",
                "rating",
                "The movie's rating, from 1 to 5.",
            ),
        ],
    };
    match kind {
        ModelKind::Actor => &ACTOR,
        ModelKind::Movie => &MOVIE,
    }
}

fn type_name(index: usize) -> String {
    format!("{}{index:04}", kind_info(model_kind(index)).type_prefix)
}

fn model_name(index: usize) -> String {
    format!("{}{index:04}", kind_info(model_kind(index)).model_prefix)
}

fn bool_exp_name(index: usize) -> String {
    format!("{}BoolExp", type_name(index))
}

/// The movie model next to actor model `index`, if the graph has one.
fn neighbour_movie(shape: &Shape, index: usize) -> Option<usize> {
    if index + 1 < shape.models {
        Some(index + 1)
    } else if index >= 1 {
        Some(index - 1)
    } else {
        None
    }
}

/// A movie model away from actor model `index`, spreading relationships
/// across the graph.
fn far_movie(shape: &Shape, index: usize) -> Option<usize> {
    let movies = shape.models / 2;
    (movies > 0).then(|| 2 * ((index / 2 * 7 + 3) % movies) + 1)
}

/// A relationship from one model's type to another model.
struct Relationship {
    name: &'static str,
    /// The target model's index.
    target: usize,
    /// Object (an actor's movie) or Array (a movie's actors).
    target_kind: ModelKind,
    source_field: &'static str,
    target_field: &'static str,
}

impl Relationship {
    fn movie(name: &'static str, target: usize) -> Self {
        Self {
            name,
            target,
            target_kind: ModelKind::Movie,
            source_field: "movieId",
            target_field: "id",
        }
    }

    /// OpenDD's `relationshipType`.
    fn relationship_type(&self) -> &'static str {
        match self.target_kind {
            ModelKind::Movie => "Object",
            ModelKind::Actor => "Array",
        }
    }
}

/// The relationships of model `index`.
fn relationships(shape: &Shape, index: usize) -> Vec<Relationship> {
    match model_kind(index) {
        ModelKind::Actor => [
            neighbour_movie(shape, index).map(|movie| Relationship::movie("movie", movie)),
            far_movie(shape, index).map(|movie| Relationship::movie("crossMovie", movie)),
        ]
        .into_iter()
        .flatten()
        .collect(),
        ModelKind::Movie => vec![Relationship {
            name: "actors",
            target: index - 1,
            target_kind: ModelKind::Actor,
            source_field: "id",
            target_field: "movieId",
        }],
    }
}

fn model_objects(shape: &Shape, index: usize, objects: &mut Vec<Value>) {
    let kind = model_kind(index);
    let info = kind_info(kind);
    let object_type = type_name(index);
    let model = model_name(index);
    let bool_exp = bool_exp_name(index);
    let root = select_many_root_field(index);
    let relationships = relationships(shape, index);
    let [(id_field, ..), (hidden_field, ..), _] = info.fields;

    objects.push(json!({
        "kind": "ObjectType",
        "version": "v1",
        "definition": {
            "name": object_type,
            "description": format!("A synthetic {} (model {index:04}).", info.noun),
            "fields": info.fields.iter().map(|(name, ty, _, description)| json!({
                "name": name,
                "type": ty,
                "description": description,
            })).collect::<Vec<_>>(),
            "graphql": {
                "typeName": object_type,
            },
            "dataConnectorTypeMapping": [
                {
                    "dataConnectorName": DATA_CONNECTOR,
                    "dataConnectorObjectType": info.ndc_type,
                    "fieldMapping": info.fields.iter().map(|(name, _, column, _)| {
                        ((*name).to_string(), json!({ "column": { "name": column } }))
                    }).collect::<serde_json::Map<_, _>>(),
                }
            ],
        },
    }));

    objects.push(json!({
        "kind": "TypePermissions",
        "version": "v1",
        "definition": {
            "typeName": object_type,
            "permissions": (0..shape.roles).map(|role| {
                let allowed: Vec<&str> = info.fields.iter()
                    .map(|(name, ..)| *name)
                    .filter(|name| role % 2 == 0 || *name != hidden_field)
                    .collect();
                json!({
                    "role": role_name(role),
                    "output": { "allowedFields": allowed },
                })
            }).collect::<Vec<_>>(),
        },
    }));

    objects.push(json!({
        "kind": "BooleanExpressionType",
        "version": "v1",
        "definition": {
            "name": bool_exp,
            "operand": {
                "object": {
                    "type": object_type,
                    "comparableFields": info.fields.iter().map(|(name, ty, ..)| json!({
                        "fieldName": name,
                        "booleanExpressionType": format!("{}BoolExp", ty.trim_end_matches('!')),
                    })).collect::<Vec<_>>(),
                    "comparableRelationships": relationships.iter().map(|relationship| json!({
                        "relationshipName": relationship.name,
                        "booleanExpressionType": bool_exp_name(relationship.target),
                    })).collect::<Vec<_>>(),
                }
            },
            "logicalOperators": { "enable": true },
            "isNull": { "enable": false },
            "graphql": { "typeName": bool_exp },
        },
    }));

    objects.push(json!({
        "kind": "Model",
        "version": "v1",
        "definition": {
            "name": model,
            "objectType": object_type,
            "description": format!(
                "Synthetic {} model {index:04}, reading the connector's `{}` collection.",
                info.noun, info.collection,
            ),
            "source": {
                "dataConnectorName": DATA_CONNECTOR,
                "collection": info.collection,
                "argumentMapping": {},
            },
            "arguments": [],
            "filterExpressionType": bool_exp,
            "orderableFields": info.fields.iter().map(|(name, ..)| json!({
                "fieldName": name,
                "orderByDirections": { "enableAll": true },
            })).collect::<Vec<_>>(),
            "graphql": {
                "selectUniques": [
                    {
                        "queryRootField": format!("{root}ById"),
                        "uniqueIdentifier": [id_field],
                    }
                ],
                "selectMany": { "queryRootField": root },
                "orderByExpressionType": format!("{object_type}OrderBy"),
            },
        },
    }));

    objects.push(json!({
        "kind": "ModelPermissions",
        "version": "v1",
        "definition": {
            "modelName": model,
            "permissions": (0..shape.roles).map(|role| json!({
                "role": role_name(role),
                "select": {
                    "filter": RowFilter::for_role(role).map(|filter| {
                        let crosses_movie = shape.permissions == Permissions::Heavy
                            && !relationships.is_empty();
                        row_filter(kind, filter, crosses_movie)
                    }),
                },
            })).collect::<Vec<_>>(),
        },
    }));

    for relationship in relationships {
        objects.push(json!({
            "kind": "Relationship",
            "version": "v1",
            "definition": {
                "name": relationship.name,
                "sourceType": object_type,
                "description": format!(
                    "The {} of {} model {index:04}, from model {:04}.",
                    match relationship.target_kind {
                        ModelKind::Actor => "actors",
                        ModelKind::Movie => "movie",
                    },
                    info.noun,
                    relationship.target,
                ),
                "target": {
                    "model": {
                        "name": model_name(relationship.target),
                        "relationshipType": relationship.relationship_type(),
                    }
                },
                "mapping": [
                    {
                        "source": { "fieldPath": [{ "fieldName": relationship.source_field }] },
                        "target": { "modelField": [{ "fieldName": relationship.target_field }] },
                    }
                ],
            },
        }));
    }
}

fn field_equals(field: &str, value: u64) -> Value {
    json!({
        "fieldComparison": {
            "field": field,
            "operator": "_eq",
            "value": { "literal": value },
        }
    })
}

/// The row filter of a model of `kind` for a role with `filter`; an actor
/// model's crosses its `movie` relationship if `crosses_movie`.
fn row_filter(kind: ModelKind, filter: RowFilter, crosses_movie: bool) -> Value {
    match kind {
        ModelKind::Actor if crosses_movie => json!({
            "or": [
                field_equals("movieId", filter.movie_id),
                {
                    "relationship": {
                        "name": "movie",
                        "predicate": field_equals("rating", filter.rating),
                    }
                },
            ]
        }),
        ModelKind::Actor => field_equals("movieId", filter.movie_id),
        ModelKind::Movie => json!({
            "or": [
                field_equals("id", filter.movie_id),
                field_equals("rating", filter.rating),
            ]
        }),
    }
}

fn scalar_boolean_expression(scalar: &str) -> Value {
    let name = format!("{scalar}BoolExp");
    json!({
        "kind": "BooleanExpressionType",
        "version": "v1",
        "definition": {
            "name": name,
            "operand": {
                "scalar": {
                    "type": scalar,
                    "comparisonOperators": [
                        { "name": "_eq", "argumentType": format!("{scalar}!") }
                    ],
                    "dataConnectorOperatorMapping": [
                        {
                            "dataConnectorName": DATA_CONNECTOR,
                            "dataConnectorScalarType": scalar,
                            "operatorMapping": { "_eq": "_eq" },
                        }
                    ],
                }
            },
            "logicalOperators": { "enable": true },
            "isNull": { "enable": true },
            "graphql": { "typeName": name },
        },
    })
}

/// The custom connector's schema, cut down to what the models use: two
/// scalars, the `actor` and `movie` object types and their collections,
/// without descriptions (the OpenDD objects carry those).
/// `tests/connector_schema.rs` checks it against the connector.
fn data_connector_link(connector_url: &str) -> Value {
    let scalar = |representation: &str| {
        json!({
            "representation": { "type": representation },
            "aggregate_functions": {},
            "comparison_operators": { "_eq": { "type": "equal" } },
            "extraction_functions": {},
        })
    };
    let object_type = |kind: ModelKind| {
        let info = kind_info(kind);
        json!({
            "fields": info.fields.iter().map(|(_, ty, column, _)| {
                (
                    (*column).to_string(),
                    json!({
                        "type": { "type": "named", "name": ty.trim_end_matches('!') },
                    }),
                )
            }).collect::<serde_json::Map<_, _>>(),
            "foreign_keys": {},
        })
    };
    let collection = |kind: ModelKind, constraint: &str| {
        let info = kind_info(kind);
        json!({
            "name": info.collection,
            "arguments": {},
            "type": info.ndc_type,
            "uniqueness_constraints": { constraint: { "unique_columns": ["id"] } },
        })
    };
    json!({
        "kind": "DataConnectorLink",
        "version": "v1",
        "definition": {
            "name": DATA_CONNECTOR,
            "url": { "singleUrl": { "value": connector_url } },
            "headers": {},
            "schema": {
                "version": "v0.2",
                "schema": {
                    "scalar_types": {
                        "Int": scalar("int32"),
                        "String": scalar("string"),
                    },
                    "object_types": {
                        "actor": object_type(ModelKind::Actor),
                        "movie": object_type(ModelKind::Movie),
                    },
                    "collections": [
                        collection(ModelKind::Actor, "ActorByID"),
                        collection(ModelKind::Movie, "MovieByID"),
                    ],
                    "functions": [],
                    "procedures": [],
                },
                "capabilities": {
                    "version": "0.2.9",
                    "capabilities": {
                        "query": {
                            "variables": {},
                            "nested_fields": {},
                            "exists": {},
                        },
                        "mutation": {},
                        "relationships": {
                            "relation_comparisons": {},
                            "order_by_aggregate": {},
                        },
                    },
                },
            },
        },
    })
}

/// The GraphQL settings of the engine's own example metadata
/// (`static/metadata.json`).
fn graphql_config() -> Value {
    json!({
        "kind": "GraphqlConfig",
        "version": "v1",
        "definition": {
            "query": {
                "rootOperationTypeName": "Query",
                "argumentsInput": { "fieldName": "args" },
                "limitInput": { "fieldName": "limit" },
                "offsetInput": { "fieldName": "offset" },
                "filterInput": {
                    "fieldName": "where",
                    "operatorNames": {
                        "and": "_and",
                        "or": "_or",
                        "not": "_not",
                        "isNull": "_is_null",
                    },
                },
                "orderByInput": {
                    "fieldName": "order_by",
                    "enumDirectionValues": { "asc": "Asc", "desc": "Desc" },
                    "enumTypeNames": [
                        { "directions": ["Asc", "Desc"], "typeName": "OrderByAscDesc" }
                    ],
                },
            },
            "mutation": { "rootOperationTypeName": "Mutation" },
        },
    })
}

/// The metadata flags of the engine's own example metadata
/// (`static/metadata.json`), so the generated graphs are checked the way
/// current metadata is.
fn flags() -> Value {
    json!({
        "require_graphql_config": true,
        "require_valid_ndc_v01_version": true,
        "bypass_relation_comparisons_ndc_capability": true,
        "require_nested_array_filtering_capability": true,
        "disallow_scalar_type_names_conflicting_with_inbuilt_types": true,
        "propagate_boolean_expression_deprecation_status": true,
        "require_unique_command_graphql_names": true,
        "allow_partial_supergraph": false,
        "json_session_variables": true,
        "disallow_array_field_compared_with_scalar_boolean_type": true,
        "allow_boolean_expression_fields_without_graphql": true,
        "require_unique_model_graphql_names": true,
        "logical_operators_in_scalar_boolean_expressions": true,
        "disallow_duplicate_names_in_boolean_expressions": true,
        "disallow_multiple_input_object_fields_in_graphql_order_by": true,
        "require_nested_support_for_order_by_expressions": true,
        "disallow_model_v1_ordering_non_scalar_fields": true,
        "disallow_invalid_headers_in_auth_config": true,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn objects(supergraph: &Value) -> &Vec<Value> {
        supergraph["subgraphs"][0]["objects"]
            .as_array()
            .expect("objects is an array")
    }

    fn count_kind(supergraph: &Value, kind: &str) -> usize {
        objects(supergraph)
            .iter()
            .filter(|object| object["kind"] == kind)
            .count()
    }

    /// Every row filter of `supergraph`'s model permissions, with its model
    /// and role.
    fn row_filters(supergraph: &Value) -> Vec<(String, String, Value)> {
        objects(supergraph)
            .iter()
            .filter(|object| object["kind"] == "ModelPermissions")
            .flat_map(|object| {
                let model = object["definition"]["modelName"].as_str().unwrap();
                object["definition"]["permissions"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(move |permission| {
                        (
                            model.to_string(),
                            permission["role"].as_str().unwrap().to_string(),
                            permission["select"]["filter"].clone(),
                        )
                    })
            })
            .collect()
    }

    /// Whether `predicate` has a `relationship` predicate anywhere in it.
    fn crosses_a_relationship(predicate: &Value) -> bool {
        match predicate {
            Value::Object(fields) => fields
                .iter()
                .any(|(key, value)| key == "relationship" || crosses_a_relationship(value)),
            Value::Array(items) => items.iter().any(crosses_a_relationship),
            _ => false,
        }
    }

    #[test]
    fn same_arguments_give_the_same_bytes() {
        for permissions in Permissions::ALL {
            for shape in presets(permissions) {
                assert_eq!(
                    to_bytes(&shape, DEFAULT_CONNECTOR_URL),
                    to_bytes(&shape, DEFAULT_CONNECTOR_URL),
                    "{shape:?}"
                );
            }
        }
    }

    #[test]
    fn heavy_is_the_default_permission_shape() {
        assert_eq!(Permissions::default(), Permissions::Heavy);
        assert_eq!(
            Shape::new(50, 10).unwrap().permissions(),
            Permissions::Heavy
        );
        assert_eq!(presets(Permissions::Heavy), PRESETS);
        for shape in PRESETS {
            assert_eq!(shape.permissions(), Permissions::Heavy);
        }
    }

    #[test]
    fn permission_shapes_parse_from_their_names() {
        for permissions in Permissions::ALL {
            assert_eq!(
                permissions.to_string().parse::<Permissions>(),
                Ok(permissions)
            );
        }
        assert_eq!("heavy".parse::<Permissions>(), Ok(Permissions::Heavy));
        assert_eq!("light".parse::<Permissions>(), Ok(Permissions::Light));
        assert_eq!(
            "Light".parse::<Permissions>(),
            Err(UnknownPermissions("Light".to_string()))
        );
    }

    #[test]
    fn light_files_have_their_own_names() {
        let shape = Shape::new(500, 10).unwrap();
        assert_eq!(shape.id(), "500m-10r");
        assert_eq!(shape.file_name(), "supergraph-500m-10r.json");
        assert_eq!(
            shape.with_permissions(Permissions::Light).file_name(),
            "supergraph-500m-10r-light.json"
        );
    }

    #[test]
    fn light_differs_from_heavy_only_in_model_permissions() {
        let heavy = generate(&Shape::new(50, 10).unwrap(), DEFAULT_CONNECTOR_URL);
        let light = generate(
            &Shape::new(50, 10)
                .unwrap()
                .with_permissions(Permissions::Light),
            DEFAULT_CONNECTOR_URL,
        );
        assert_ne!(heavy, light);
        assert_eq!(heavy["flags"], light["flags"]);
        let (heavy, light) = (objects(&heavy), objects(&light));
        assert_eq!(heavy.len(), light.len());
        for (heavy, light) in heavy.iter().zip(light) {
            assert_eq!(heavy["kind"], light["kind"]);
            if heavy["kind"] != "ModelPermissions" {
                assert_eq!(heavy, light);
            }
        }
    }

    #[test]
    fn no_light_row_filter_crosses_a_relationship() {
        let odd_shapes = [(1, 3), (2, 2), (7, 4)]
            .map(|(models, roles)| Shape::new(models, roles).unwrap())
            .map(|shape| shape.with_permissions(Permissions::Light));
        for shape in odd_shapes.into_iter().chain(presets(Permissions::Light)) {
            let filters = row_filters(&generate(&shape, DEFAULT_CONNECTOR_URL));
            assert_eq!(filters.len(), shape.models() * shape.roles());
            for (model, role, filter) in filters {
                assert!(
                    !crosses_a_relationship(&filter),
                    "{shape:?}: {model}, {role}: {filter}"
                );
                // Every role but admin is still filtered.
                assert_eq!(filter.is_null(), role == "admin", "{model}, {role}");
            }
        }
    }

    #[test]
    fn heavy_actor_row_filters_cross_the_movie_relationship() {
        let shape = Shape::new(50, 20).unwrap();
        for (model, role, filter) in row_filters(&generate(&shape, DEFAULT_CONNECTOR_URL)) {
            let crosses = model.starts_with("Actors") && role != "admin";
            assert_eq!(
                crosses_a_relationship(&filter),
                crosses,
                "{model}, {role}: {filter}"
            );
        }
    }

    #[test]
    fn different_arguments_give_different_bytes() {
        let shape = Shape::new(50, 10).unwrap();
        let other_url = to_bytes(&shape, "http://127.0.0.1:1");
        let base = to_bytes(&shape, DEFAULT_CONNECTOR_URL);
        assert_ne!(base, other_url);
        assert_ne!(
            base,
            to_bytes(&Shape::new(50, 11).unwrap(), DEFAULT_CONNECTOR_URL)
        );
        assert_ne!(
            base,
            to_bytes(&Shape::new(51, 10).unwrap(), DEFAULT_CONNECTOR_URL)
        );
    }

    #[test]
    fn presets_cover_every_model_and_role_count() {
        for models in MODEL_COUNTS {
            for roles in ROLE_COUNTS {
                assert!(PRESETS.contains(&Shape::new(models, roles).unwrap()));
            }
        }
        assert_eq!(PRESETS.len(), MODEL_COUNTS.len() * ROLE_COUNTS.len());
    }

    #[test]
    fn a_supergraph_has_one_model_and_its_permissions_per_model() {
        let shape = Shape::new(500, 10).unwrap();
        let supergraph = generate(&shape, DEFAULT_CONNECTOR_URL);
        for kind in ["Model", "ObjectType", "TypePermissions", "ModelPermissions"] {
            assert_eq!(count_kind(&supergraph, kind), 500, "{kind}");
        }
        // 250 actor models with two relationships each, 250 movie models
        // with one.
        assert_eq!(count_kind(&supergraph, "Relationship"), 750);
        for object in objects(&supergraph) {
            if object["kind"] == "ModelPermissions" {
                let roles: Vec<&str> = object["definition"]["permissions"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|permission| permission["role"].as_str().unwrap())
                    .collect();
                assert_eq!(roles, shape.role_names());
            }
        }
    }

    #[test]
    fn every_model_and_field_has_a_description() {
        let supergraph = generate(&Shape::new(4, 2).unwrap(), DEFAULT_CONNECTOR_URL);
        for object in objects(&supergraph) {
            let definition = &object["definition"];
            match object["kind"].as_str().unwrap() {
                "Model" | "Relationship" => assert!(definition["description"].is_string()),
                "ObjectType" => {
                    assert!(definition["description"].is_string());
                    for field in definition["fields"].as_array().unwrap() {
                        assert!(field["description"].is_string(), "{field}");
                    }
                }
                _ => {}
            }
        }
    }

    #[test]
    fn role_names_start_with_admin() {
        assert_eq!(Shape::new(1, 1).unwrap().role_names(), ["admin"]);
        assert_eq!(
            Shape::new(1, 3).unwrap().role_names(),
            ["admin", "role01", "role02"]
        );
        assert_eq!(role_name(19), "role19");
    }

    #[test]
    fn only_admin_has_no_row_filter() {
        assert_eq!(RowFilter::for_role(0), None);
        for role in 1..20 {
            let filter = RowFilter::for_role(role).unwrap();
            assert!((1..=5).contains(&filter.movie_id));
            assert!((4..=5).contains(&filter.rating));
        }
    }

    #[test]
    fn empty_shapes_are_refused() {
        assert_eq!(Shape::new(0, 1), Err(ShapeError::NoModels));
        assert_eq!(Shape::new(1, 0), Err(ShapeError::NoRoles));
    }

    #[test]
    fn relationships_point_at_movie_models_that_exist() {
        for models in [1, 2, 3, 7, 50] {
            let shape = Shape::new(models, 1).unwrap();
            for index in 0..models {
                for relationship in relationships(&shape, index) {
                    let target = relationship.target;
                    assert!(target < models, "{models} models, model {index}");
                    let expected = match model_kind(index) {
                        ModelKind::Actor => ModelKind::Movie,
                        ModelKind::Movie => ModelKind::Actor,
                    };
                    assert_eq!(model_kind(target), expected);
                    assert_eq!(relationship.target_kind, expected);
                }
            }
        }
    }
}
