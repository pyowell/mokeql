//! No output of the engine names the upstream brand: not the generated JSON
//! Schemas, not GraphQL introspection or the federation SDL, not the JSON:API
//! OpenAPI schema, not the `mokeql` command line's help or errors, and not the
//! headers or bodies of its responses, errors included
//! (docs/spec/08-rebranding.md, "CI guard", item 4; ADR 0004; ticket #23).
//!
//! `cargo xtask brand-check` guards the files; this guards what users see,
//! wherever it is built, so a brand name that reaches output through a
//! dependency, a `format!` or a generated description is caught too.
//!
//! The sample engine is the dev metadata, `static/metadata.json` (the one
//! `just run` and the compose `engine` service serve: 17 models, their
//! relationships, two roles, Apollo federation), with its data connector
//! link pointed at a closed local port and its link headers dropped, so the
//! sample itself names no brand and any name found came from the engine.
//! Authentication is JWT, with a no-auth alternative mode and a webhook mode
//! whose hook is not there. Needs no services: every connector and webhook
//! call fails, and those failures are among the error bodies checked.
//!
//! The brand is spelled in two pieces, as in `mokeql_binary.rs`, so the check
//! itself adds no match; the file's one `brand-allowlist.toml` line is the
//! import of the auth config type, from a crate that keeps its name until
//! phase B.

use std::fmt::Write as _;
use std::net::{SocketAddr, TcpListener};
use std::path::{Path, PathBuf};
use std::process::Command;

use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{HeaderMap, Method, Request, StatusCode, header};
use engine_types::ExposeInternalErrors;
use http_body_util::BodyExt;
use jsonwebtoken::{EncodingKey, Header, encode};
use serde_json::{Value, json};
use tower::ServiceExt;
use tower_http::compression::CompressionLayer;

/// The upstream brand, lower case, in two pieces: `cargo xtask brand-check`
/// counts the whole word in every file, and this guard is not a use of it.
const UPSTREAM_BRAND: &str = concat!("has", "ura");

/// Third-party names that contain the brand and that output may carry, with
/// why. Each is a whole URL prefix, so the brand anywhere else still counts.
const THIRD_PARTY: &[(&str, &str)] = &[(
    concat!(
        "https://raw.githubusercontent.com/",
        "has",
        "ura",
        "/ndc-spec/"
    ),
    "the NDC specification's own JSON Schemas, which the metadata JSON Schema \
     references for a connector's schema and capabilities: a third-party \
     dependency (spec 08, \"Third-party dependencies\")",
)];

/// The binary, as Cargo built it for this test run.
const MOKEQL: &str = env!("CARGO_BIN_EXE_mokeql");

/// The HS256 key of the test auth config.
const JWT_KEY: &str = "no-upstream-brand-test-secret";

/// The request body limit of the test router: small enough to send a body
/// over it cheaply, large enough for the introspection query.
const REQUEST_BODY_LIMIT: usize = 64 * 1024;

/// GraphiQL's introspection query: every type, field, argument, enum value
/// and directive, with descriptions and deprecation reasons.
const INTROSPECTION_QUERY: &str = r"
query IntrospectionQuery {
  __schema {
    description
    queryType { name }
    mutationType { name }
    subscriptionType { name }
    types { ...FullType }
    directives { name description locations isRepeatable args { ...InputValue } }
  }
}
fragment FullType on __Type {
  kind name description specifiedByURL
  fields(includeDeprecated: true) {
    name description args { ...InputValue } type { ...TypeRef } isDeprecated deprecationReason
  }
  inputFields { ...InputValue }
  interfaces { ...TypeRef }
  enumValues(includeDeprecated: true) { name description isDeprecated deprecationReason }
  possibleTypes { ...TypeRef }
}
fragment InputValue on __InputValue {
  name description type { ...TypeRef } defaultValue isDeprecated deprecationReason
}
fragment TypeRef on __Type {
  kind name ofType { kind name ofType { kind name ofType { kind name ofType {
    kind name ofType { kind name ofType { kind name ofType { kind name } } } } } } }
}
";

// ---------------------------------------------------------------------------
// Finding the brand

/// Where an output came from, and what it was.
struct Output {
    source: String,
    text: String,
}

impl Output {
    fn new(source: impl Into<String>, text: impl Into<String>) -> Self {
        Self {
            source: source.into(),
            text: text.into(),
        }
    }
}

/// Each place `text` names the upstream brand, in any case, outside the
/// third-party names, with up to 60 bytes around it.
fn brand_mentions(text: &str) -> Vec<String> {
    let mut lower = text.to_ascii_lowercase();
    for (allowed, _why) in THIRD_PARTY {
        // Blanked to spaces of the same length, so offsets still match `text`.
        lower = lower.replace(&allowed.to_ascii_lowercase(), &" ".repeat(allowed.len()));
    }
    lower
        .match_indices(UPSTREAM_BRAND)
        .map(|(at, _)| {
            let mut start = at.saturating_sub(60);
            while !text.is_char_boundary(start) {
                start -= 1;
            }
            let mut end = (at + UPSTREAM_BRAND.len() + 60).min(text.len());
            while !text.is_char_boundary(end) {
                end += 1;
            }
            text[start..end].to_owned()
        })
        .collect()
}

/// Fails, listing every mention, if any output names the brand.
fn assert_no_brand(outputs: &[Output]) {
    assert!(!outputs.is_empty(), "nothing was checked");
    let leaks: Vec<String> = outputs
        .iter()
        .flat_map(|output| {
            brand_mentions(&output.text)
                .into_iter()
                .map(move |mention| format!("{}: …{mention}…", output.source))
        })
        .collect();
    assert!(
        leaks.is_empty(),
        "{} output(s) name the upstream brand:\n{}",
        leaks.len(),
        leaks.join("\n")
    );
}

// ---------------------------------------------------------------------------
// The sample engine

/// A local URL nothing listens on: the port of a listener that was closed.
fn closed_url() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind a port");
    let port = listener.local_addr().expect("an address").port();
    drop(listener);
    format!("http://127.0.0.1:{port}")
}

fn repository_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// The dev metadata, with its connector link at `connector_url` and without
/// the link's headers (sent only to the connector; one is named after
/// upstream's plugin auth example header, an open question on #21).
fn sample_metadata(connector_url: &str) -> String {
    let text = std::fs::read_to_string(repository_root().join("static/metadata.json"))
        .expect("read static/metadata.json");
    let mut metadata: Value = serde_json::from_str(&text).expect("the metadata is JSON");
    let mut links = 0;
    for subgraph in metadata["subgraphs"].as_array_mut().into_iter().flatten() {
        for object in subgraph["objects"].as_array_mut().into_iter().flatten() {
            if object["kind"] == "DataConnectorLink" {
                let definition = object["definition"]
                    .as_object_mut()
                    .expect("a link definition");
                definition.insert(
                    "url".to_owned(),
                    json!({ "singleUrl": { "value": connector_url } }),
                );
                definition.remove("headers");
                links += 1;
            }
        }
    }
    assert_eq!(links, 1, "the dev metadata has one data connector link");
    metadata.to_string()
}

/// JWT authentication by default; the alternative mode `guest` is no
/// authentication as `admin`, and `hook` is a webhook at `webhook_url`.
fn sample_auth_config(webhook_url: &str) -> String {
    json!({
        "version": "v4",
        "definition": {
            "mode": {
                "jwt": {
                    "claimsConfig": {
                        "namespace": { "claimsFormat": "Json", "location": "/claims" }
                    },
                    "tokenLocation": { "type": "BearerAuthorization" },
                    "key": {
                        "fixed": { "algorithm": "HS256", "key": { "value": JWT_KEY } }
                    }
                }
            },
            "alternativeModes": [
                {
                    "identifier": "guest",
                    "config": { "noAuth": { "role": "admin", "sessionVariables": {} } }
                },
                {
                    "identifier": "hook",
                    "config": {
                        "webhook": {
                            "url": { "value": format!("{webhook_url}/validate-request") },
                            "method": "POST"
                        }
                    }
                }
            ]
        }
    })
    .to_string()
}

/// A JWT for the role `user_1`, which may also act as `admin`.
fn token() -> String {
    let claims = json!({
        "sub": "1",
        "iat": 1_700_000_000_u64,
        "exp": 4_102_444_800_u64,
        "claims": {
            (mokeql_brand::JWT_DEFAULT_ROLE_CLAIM): "user_1",
            (mokeql_brand::JWT_ALLOWED_ROLES_CLAIM): ["user_1", "admin"],
            "x-mokeql-user-id": "1",
        },
    });
    encode(
        &Header::default(),
        &claims,
        &EncodingKey::from_secret(JWT_KEY.as_bytes()),
    )
    .expect("the test JWT encodes")
}

/// The engine's routes as the `mokeql` binary serves them (base routes,
/// JSON:API, CORS for any origin, compression), on the sample.
fn sample_engine(expose_internal_errors: ExposeInternalErrors) -> axum::Router {
    let unreachable = closed_url();
    let (metadata, auth_config) = engine::resolve_metadata(
        &sample_metadata(&unreachable),
        &sample_auth_config(&unreachable),
        &metadata_resolve::configuration::Configuration::default(),
    )
    .expect("the sample metadata and auth config resolve");
    let state = engine::build_state(
        expose_internal_errors,
        auth_config,
        metadata,
        mokeql_brand::AUTH_MODE_HEADER.to_owned(),
        30 * 1024 * 1024,
    )
    .expect("the engine state builds");
    engine::get_base_routes(state.clone(), REQUEST_BODY_LIMIT)
        .merge(engine::get_jsonapi_route(state))
        .layer(engine::get_cors_layer(&[]))
        .layer(CompressionLayer::new())
}

// ---------------------------------------------------------------------------
// Requests

/// A response's status, headers and body.
struct Response {
    status: StatusCode,
    headers: HeaderMap,
    body: String,
}

impl Response {
    /// Whether it reports an error: a status other than 2xx, or a GraphQL
    /// response with `errors`.
    fn is_error(&self) -> bool {
        !self.status.is_success()
            || serde_json::from_str::<Value>(&self.body)
                .is_ok_and(|body| body.get("errors").is_some_and(|errors| !errors.is_null()))
    }

    /// Its headers and body as outputs, named after the request.
    fn outputs(self, name: &str) -> [Output; 2] {
        [
            Output::new(format!("{name}, headers"), self.headers_text()),
            Output::new(format!("{name}, body"), self.body),
        ]
    }

    fn headers_text(&self) -> String {
        let mut text = format!("{}\n", self.status);
        for (name, value) in &self.headers {
            let value = String::from_utf8_lossy(value.as_bytes());
            writeln!(text, "{name}: {value}").expect("writing to a String cannot fail");
        }
        text
    }
}

async fn send(router: &axum::Router, mut request: Request<Body>) -> Response {
    // What `into_make_service_with_connect_info` adds when the binary serves.
    request
        .extensions_mut()
        .insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 0))));
    let response = router
        .clone()
        .oneshot(request)
        .await
        .expect("the router answers");
    let status = response.status();
    let headers = response.headers().clone();
    let body = response
        .into_body()
        .collect()
        .await
        .expect("the body reads")
        .to_bytes();
    Response {
        status,
        headers,
        body: String::from_utf8_lossy(&body).into_owned(),
    }
}

/// How a request authenticates.
#[derive(Clone, Copy)]
enum Auth {
    /// The default mode, JWT, with no token.
    None,
    /// The default mode with a valid token for `user_1`.
    Token,
    /// The default mode with a token that is not a JWT.
    BadToken,
    /// The no-auth alternative mode, as `admin`.
    Guest,
    /// The webhook alternative mode, whose hook is not there.
    Hook,
    /// An alternative mode the auth config does not have.
    UnknownMode,
}

fn request(method: Method, uri: &str, auth: Auth, body: Body) -> Request<Body> {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::ORIGIN, "https://client.example");
    builder = match auth {
        Auth::None => builder,
        Auth::Token => builder.header(header::AUTHORIZATION, format!("Bearer {}", token())),
        Auth::BadToken => builder.header(header::AUTHORIZATION, "Bearer not-a-jwt"),
        Auth::Guest => builder.header(mokeql_brand::AUTH_MODE_HEADER, "guest"),
        Auth::Hook => builder.header(mokeql_brand::AUTH_MODE_HEADER, "hook"),
        Auth::UnknownMode => builder.header(mokeql_brand::AUTH_MODE_HEADER, "nobody"),
    };
    builder.body(body).expect("the request builds")
}

/// A GraphQL POST of `body` (a JSON value or raw text) to `uri`.
fn graphql(uri: &str, auth: Auth, body: impl Into<String>) -> Request<Body> {
    let mut request = request(Method::POST, uri, auth, Body::from(body.into()));
    request.headers_mut().insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_static("application/json"),
    );
    request
}

fn query(text: &str) -> String {
    json!({ "query": text }).to_string()
}

/// The brand as a product name is written, capitalized.
fn capitalized_brand() -> String {
    let (first, rest) = UPSTREAM_BRAND.split_at(1);
    first.to_uppercase() + rest
}

// ---------------------------------------------------------------------------
// The sample names no brand, so what is found is the engine's

#[test]
fn the_sample_names_no_brand() {
    let unreachable = closed_url();
    assert_no_brand(&[
        Output::new("sample metadata", sample_metadata(&unreachable)),
        Output::new("sample auth config", sample_auth_config(&unreachable)),
        Output::new("sample token", token()),
    ]);
}

// ---------------------------------------------------------------------------
// Generated JSON Schemas

#[test]
fn the_generated_json_schemas_do_not_name_the_brand() {
    let metadata = open_dds::traits::gen_root_schema_for::<open_dds::Metadata>(
        &mut schemars::r#gen::SchemaGenerator::default(),
    );
    let auth_config = open_dds::traits::gen_root_schema_for::<hasura_authn::AuthConfig>(
        &mut schemars::r#gen::SchemaGenerator::default(),
    );
    let analytics = schemars::schema_for!(query_usage_analytics::GqlOperation);
    assert_no_brand(&[
        Output::new("metadata JSON Schema", pretty(&metadata)),
        Output::new("auth config JSON Schema", pretty(&auth_config)),
        Output::new("query usage analytics JSON Schema", pretty(&analytics)),
    ]);
}

/// A schema as its golden file holds it.
fn pretty(schema: &impl serde::Serialize) -> String {
    serde_json::to_string_pretty(schema).expect("a schema serializes")
}

// ---------------------------------------------------------------------------
// GraphQL introspection, the federation SDL and the JSON:API schema

#[tokio::test]
async fn introspection_and_served_schemas_do_not_name_the_brand() {
    let router = sample_engine(ExposeInternalErrors::Expose);
    let mut outputs = Vec::new();
    for (role, auth) in [("admin", Auth::Guest), ("user_1", Auth::Token)] {
        let response = send(
            &router,
            graphql("/graphql", auth, query(INTROSPECTION_QUERY)),
        )
        .await;
        assert_eq!(response.status, StatusCode::OK, "{}", response.body);
        assert!(!response.is_error(), "{}", response.body);
        // The sample's types are there: this is the real schema.
        assert!(
            response.body.contains("\"ArticleMany\""),
            "{}",
            response.body
        );
        outputs.push(Output::new(
            format!("GraphQL introspection as {role}"),
            response.body,
        ));
    }

    let sdl = send(
        &router,
        graphql("/graphql", Auth::Guest, query("{ _service { sdl } }")),
    )
    .await;
    assert!(!sdl.is_error(), "{}", sdl.body);
    outputs.push(Output::new("Apollo federation SDL", sdl.body));

    for endpoint in ["/v1/jsonapi", "/v1/rest"] {
        let schema = send(
            &router,
            request(
                Method::GET,
                &format!("{endpoint}/__schema"),
                Auth::Guest,
                Body::empty(),
            ),
        )
        .await;
        assert_eq!(schema.status, StatusCode::OK, "{}", schema.body);
        assert!(schema.body.contains("MokeQL"), "{}", schema.body);
        outputs.push(Output::new(format!("{endpoint}/__schema"), schema.body));
    }
    assert_no_brand(&outputs);
}

// ---------------------------------------------------------------------------
// Response headers and error bodies

/// What a request's response must be, besides naming no brand.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Expect {
    /// An error (a non-2xx status or GraphQL `errors`), so that error bodies
    /// are really seen.
    Error,
    /// Anything: a success whose headers count, or a response whose kind is
    /// not this test's concern.
    Any,
}

/// The requests whose responses are checked, by name.
fn requests() -> Vec<(&'static str, Expect, Request<Body>)> {
    let big_query = query(&format!(
        "{{ {} }}",
        "__typename ".repeat(REQUEST_BODY_LIMIT / 8)
    ));
    vec![
        // Successes: their headers count.
        (
            "GraphiQL page",
            Expect::Any,
            request(Method::GET, "/", Auth::None, Body::empty()),
        ),
        (
            "health",
            Expect::Any,
            request(Method::GET, "/health", Auth::None, Body::empty()),
        ),
        ("CORS preflight", Expect::Any, {
            let mut preflight = request(Method::OPTIONS, "/graphql", Auth::None, Body::empty());
            preflight.headers_mut().insert(
                header::ACCESS_CONTROL_REQUEST_METHOD,
                header::HeaderValue::from_static("POST"),
            );
            preflight
        }),
        (
            "typename query",
            Expect::Any,
            graphql("/graphql", Auth::Token, query("{ __typename }")),
        ),
        // Authentication errors.
        (
            "no token",
            Expect::Error,
            graphql("/graphql", Auth::None, query("{ __typename }")),
        ),
        (
            "a token that is not a JWT",
            Expect::Error,
            graphql("/graphql", Auth::BadToken, query("{ __typename }")),
        ),
        (
            "an unknown auth mode",
            Expect::Error,
            graphql("/graphql", Auth::UnknownMode, query("{ __typename }")),
        ),
        (
            "an unreachable auth webhook",
            Expect::Error,
            graphql("/graphql", Auth::Hook, query("{ __typename }")),
        ),
        ("a role the token does not allow", Expect::Error, {
            let mut request = graphql("/graphql", Auth::Token, query("{ __typename }"));
            request.headers_mut().insert(
                mokeql_brand::ROLE_SESSION_VARIABLE,
                header::HeaderValue::from_static("editor"),
            );
            request
        }),
        // Request errors.
        (
            "a body that is not JSON",
            Expect::Error,
            graphql("/graphql", Auth::Guest, "{ not json"),
        ),
        (
            "a body without a query",
            Expect::Error,
            graphql("/graphql", Auth::Guest, json!({}).to_string()),
        ),
        (
            "a body over the limit",
            Expect::Error,
            graphql("/graphql", Auth::Guest, big_query),
        ),
        (
            "no content type",
            Expect::Error,
            request(
                Method::POST,
                "/graphql",
                Auth::Guest,
                Body::from(query("{ __typename }")),
            ),
        ),
        (
            "a GraphQL syntax error",
            Expect::Error,
            graphql("/graphql", Auth::Guest, query("{ ArticleMany {")),
        ),
        (
            "an unknown field",
            Expect::Error,
            graphql("/graphql", Auth::Guest, query("{ NoSuchField }")),
        ),
        (
            "an unknown argument",
            Expect::Error,
            graphql(
                "/graphql",
                Auth::Guest,
                query("{ ArticleMany(nope: 1) { __typename } }"),
            ),
        ),
        (
            "a variable of the wrong type",
            Expect::Error,
            graphql(
                "/graphql",
                Auth::Guest,
                json!({
                    "query": "query Q($n: Int) { ArticleMany(limit: $n) { __typename } }",
                    "variables": { "n": "ten" },
                })
                .to_string(),
            ),
        ),
        (
            "an unknown operation name",
            Expect::Error,
            graphql(
                "/graphql",
                Auth::Guest,
                json!({
                    "query": "query A { __typename }",
                    "operationName": "B",
                })
                .to_string(),
            ),
        ),
        (
            "a field the role may not see",
            Expect::Error,
            graphql(
                "/graphql",
                Auth::Token,
                query("{ AuthorMany { __typename } }"),
            ),
        ),
        (
            "a subscription over HTTP",
            Expect::Error,
            graphql(
                "/graphql",
                Auth::Guest,
                query("subscription { ArticleMany { __typename } }"),
            ),
        ),
        (
            "a WebSocket GET without upgrade",
            Expect::Error,
            request(Method::GET, "/graphql", Auth::Guest, Body::empty()),
        ),
        // Execution errors: the connector is not there.
        (
            "a query whose connector is down",
            Expect::Error,
            graphql(
                "/graphql",
                Auth::Guest,
                query("{ ArticleMany { __typename } }"),
            ),
        ),
        (
            "a query by key whose connector is down",
            Expect::Error,
            graphql(
                "/graphql",
                Auth::Guest,
                query("{ ArticleByID(article_id: 1) { __typename } }"),
            ),
        ),
        // Whether explain reports a failing connector as an error is not checked.
        (
            "an explain whose connector is down",
            Expect::Any,
            graphql(
                "/v1/explain",
                Auth::Guest,
                query("{ ArticleMany { __typename } }"),
            ),
        ),
        (
            "an explain of a bad query",
            Expect::Error,
            graphql("/v1/explain", Auth::Guest, query("{ NoSuchField }")),
        ),
        // JSON:API errors.
        (
            "a JSON:API model whose connector is down",
            Expect::Error,
            request(
                Method::GET,
                "/v1/jsonapi/default/Article",
                Auth::Guest,
                Body::empty(),
            ),
        ),
        (
            "an unknown JSON:API model",
            Expect::Error,
            request(
                Method::GET,
                "/v1/jsonapi/default/NoSuchModel",
                Auth::Guest,
                Body::empty(),
            ),
        ),
        (
            "a JSON:API request with no token",
            Expect::Error,
            request(
                Method::GET,
                "/v1/jsonapi/default/Article",
                Auth::None,
                Body::empty(),
            ),
        ),
        // Routing errors.
        (
            "an unknown route",
            Expect::Error,
            request(Method::GET, "/no-such-route", Auth::None, Body::empty()),
        ),
        (
            "a method the route does not take",
            Expect::Error,
            request(Method::DELETE, "/health", Auth::None, Body::empty()),
        ),
    ]
}

async fn check_headers_and_error_bodies(expose_internal_errors: ExposeInternalErrors) {
    let router = sample_engine(expose_internal_errors);
    let mut outputs = Vec::new();
    let mut not_errors = Vec::new();
    for (name, expect, request) in requests() {
        let response = send(&router, request).await;
        if expect == Expect::Error && !response.is_error() {
            not_errors.push(format!("{name}: {} {}", response.status, response.body));
        }
        outputs.extend(response.outputs(name));
    }
    assert!(
        not_errors.is_empty(),
        "these requests should have got an error:\n{}",
        not_errors.join("\n")
    );
    assert_no_brand(&outputs);
}

#[tokio::test]
async fn response_headers_and_error_bodies_do_not_name_the_brand() {
    check_headers_and_error_bodies(ExposeInternalErrors::Expose).await;
}

#[tokio::test]
async fn censored_error_bodies_do_not_name_the_brand() {
    check_headers_and_error_bodies(ExposeInternalErrors::Censor).await;
}

// ---------------------------------------------------------------------------
// The command line

/// Runs `mokeql` with `args` and no inherited environment (clap shows the
/// value of any set variable an option reads). Returns whether it succeeded,
/// and its standard output and error.
fn mokeql(args: &[&str]) -> (bool, String) {
    let output = Command::new(MOKEQL)
        .env_clear()
        .args(args)
        .output()
        .unwrap_or_else(|error| panic!("could not run {MOKEQL}: {error}"));
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    (output.status.success(), text)
}

/// Writes `contents` to `name` in `dir`, and returns its path as text.
fn write_file(dir: &Path, name: &str, contents: &str) -> String {
    let path = dir.join(name);
    std::fs::write(&path, contents).expect("write a temporary file");
    path.to_str().expect("a UTF-8 path").to_owned()
}

#[test]
fn the_command_line_help_and_errors_do_not_name_the_brand() {
    let dir = std::env::temp_dir().join(format!("mokeql-no-upstream-brand-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create a temporary directory");
    let auth = &write_file(&dir, "auth_config.json", &sample_auth_config(&closed_url()));
    let bad = &write_file(
        &dir,
        "bad_metadata.json",
        r#"{ "version": "v3", "subgraphs": [ { "name": "default", "objects": [
            { "kind": "Model", "version": "v1", "definition": { "name": "Nothing",
              "objectType": "NoSuchType", "source": null, "orderableFields": [] } }
        ] } ] }"#,
    );
    let not = &write_file(&dir, "not_metadata.json", "{ \"version\": \"v0\" }");

    let mut outputs = Vec::new();
    // Whether each succeeds; `None` where the exit status is not checked: the
    // binary prints a startup error and still exits 0 (upstream behaviour,
    // outside this test's concern, which is what it prints).
    let cases: [(&str, &[&str], Option<bool>); 9] = [
        ("--help", &["--help"], Some(true)),
        ("-h", &["-h"], Some(true)),
        ("--version", &["--version"], Some(true)),
        ("migrate --help", &["migrate", "--help"], Some(true)),
        ("an unknown option", &["--no-such-option"], Some(false)),
        ("no metadata path", &[], Some(false)),
        (
            "migrate of a missing path",
            &["migrate", "/no/such/metadata.json"],
            Some(false),
        ),
        (
            "metadata that does not resolve",
            &["--metadata-path", bad, "--authn-config-path", auth],
            None,
        ),
        (
            "a file that is not metadata",
            &["--metadata-path", not, "--authn-config-path", auth],
            None,
        ),
    ];
    for (name, args, succeeds) in cases {
        let (succeeded, text) = mokeql(args);
        if let Some(succeeds) = succeeds {
            assert_eq!(succeeded, succeeds, "mokeql {name}:\n{text}");
        }
        assert!(!text.trim().is_empty(), "mokeql {name} printed nothing");
        if succeeds != Some(true) {
            assert!(
                text.to_lowercase().contains("error"),
                "mokeql {name} printed no error:\n{text}"
            );
        }
        outputs.push(Output::new(format!("mokeql {name}"), text));
    }
    let _ = std::fs::remove_dir_all(&dir);
    assert_no_brand(&outputs);
}

// ---------------------------------------------------------------------------
// The check fails when output names the brand

#[test]
fn the_check_finds_the_brand_in_any_case_with_its_context() {
    let text = format!(
        "{{\"errors\":[{{\"message\":\"{} said no\"}}]}} and {} too",
        capitalized_brand(),
        UPSTREAM_BRAND.to_uppercase()
    );
    let mentions = brand_mentions(&text);
    assert_eq!(mentions.len(), 2, "{mentions:?}");
    assert!(mentions[0].contains("said no"), "{mentions:?}");
}

#[test]
fn only_the_third_party_urls_are_not_counted() {
    let ndc_spec = THIRD_PARTY[0].0;
    let text = format!(
        "{{\"$ref\": \"{ndc_spec}v0.2.11/schema.json\", \"description\": \"by {UPSTREAM_BRAND}\"}}"
    );
    assert_eq!(
        brand_mentions(&format!("{ndc_spec}x")),
        Vec::<String>::new()
    );
    let mentions = brand_mentions(&text);
    assert_eq!(mentions.len(), 1, "{mentions:?}");
    assert!(
        mentions[0].ends_with(&format!("by {UPSTREAM_BRAND}\"}}")),
        "{mentions:?}"
    );
}

#[test]
#[should_panic(expected = "name the upstream brand")]
fn the_assertion_fails_on_a_mention() {
    assert_no_brand(&[Output::new(
        "an error body",
        format!("{UPSTREAM_BRAND} error"),
    )]);
}

/// End to end: an error body that names the brand fails the check. The
/// engine echoes an unknown field's name in its validation error, so a field
/// named after the brand puts the brand in a real error body, as a change
/// that put it in an error message would.
#[tokio::test]
async fn an_error_body_naming_the_brand_fails_the_check() {
    let router = sample_engine(ExposeInternalErrors::Expose);
    let field = format!("{}Field", capitalized_brand());
    let request = graphql("/graphql", Auth::Guest, query(&format!("{{ {field} }}")));
    let [headers, body] = send(&router, request)
        .await
        .outputs("an unknown field named after the brand");
    assert!(body.text.contains("errors"), "{}", body.text);
    assert_eq!(brand_mentions(&headers.text), Vec::<String>::new());
    assert!(
        brand_mentions(&body.text)
            .iter()
            .any(|mention| mention.contains(&field)),
        "{}",
        body.text
    );
    let result = std::panic::catch_unwind(|| assert_no_brand(&[body]));
    assert!(
        result.is_err(),
        "the check passed an error body naming the brand"
    );
}
