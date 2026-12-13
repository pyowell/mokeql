//! The mcpfs compatibility test (spec 14, item 5; #107): `/mcp` mounted as a
//! filesystem by mcpfs (<https://github.com/openai/mcpfs>, pinned in
//! `xtask/src/main.rs`) over Streamable HTTP with a bearer JWT in
//! `MCPFS_BEARER_TOKEN` and over stdio with a fixed local role, shows an
//! agent the same thing through files as rmcp's client sees through MCP,
//! for two roles in each tool mode:
//!
//! - per-model mode: the chinook workload's metadata (four models, below the
//!   compact threshold), roles `admin` and `user_nested_relationship`;
//! - compact mode: the 50-model, 10-role light synthetic preset (above the
//!   threshold, so `auto` chooses compact mode), roles `admin` and `role01`.
//!
//! For each role it checks that `tools/` holds exactly the role's tools; that
//! each tool's `--help` shows every argument with its type, and the
//! descriptions, defaults and allowed values of the input schema; that calls
//! with named options (flat arguments in per-model mode) print what
//! `tools/call` returns; that every listed resource (`mokeql://schema`, the
//! model cards, context, glossary and skill files) reads with the bytes of
//! `resources/read`. Only admin negotiates skills and reads the known
//! `SKILL.md`. The test also checks that
//! `resources/` holds nothing else; and that the second role sees its own
//! catalog, not `admin`'s. Every check runs and is reported before the test
//! fails, so one run on boat shows all of them. A recording layer in front of
//! the routes logs every request mcpfs sends, which shows the protocol era it
//! speaks.
//!
//! It needs Linux with FUSE (`/dev/fuse`, `fusermount3`), the mcpfs FUSE
//! binary in `MCPFS_FUSEFS`, and the Docker services ndc-postgres NDC v0.1 at
//! `localhost:8080` and the custom connector at `localhost:8102`, so it is
//! ignored and `cargo xtask pr` never runs it. `cargo xtask mcpfs` builds
//! mcpfs, starts the services and runs it, on a boat sandbox:
//!
//! ```text
//! .github/boat/run bash -c '.github/boat/setup --mcpfs && cargo xtask mcpfs'
//! ```

#![allow(
    clippy::print_stdout,
    reason = "the test reports every check and the requests mcpfs sent, for the run's log"
)]

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::{Request, State};
use axum::middleware::Next;
use axum::response::Response;
use jsonwebtoken::{EncodingKey, Header, encode};
use rmcp::{
    ClientLifecycleMode, ClientServiceExt, RoleClient,
    model::{
        CallToolRequestParams, ClientConfig, ProtocolVersion, ReadResourceRequestParams,
        ResourceContents,
    },
    service::RunningService,
    transport::{
        StreamableHttpClientTransport, streamable_http_client::StreamableHttpClientTransportConfig,
    },
};
use serde_json::{Map, Value, json};
use synthetic_supergraph::{DEFAULT_CONNECTOR_URL, Permissions, Shape};

const JWT_KEY: &str = "mcpfs-test-secret";

/// The environment variable that names the mcpfs FUSE binary.
const MCPFS_FUSEFS: &str = "MCPFS_FUSEFS";

/// The bearer token variable mcpfs reads for a single unnamed HTTP server
/// (`vfs/src/session.rs`, `LEGACY_TOKEN_ENV`).
const BEARER_TOKEN_ENV: &str = "MCPFS_BEARER_TOKEN";

/// How long a mount may take to discover the catalog and appear.
const MOUNT_TIMEOUT: Duration = Duration::from_secs(120);

/// The chinook workload's metadata (`crates/latency-harness/workloads/chinook.json`).
const CHINOOK: &[&str] = &[
    "crates/engine/tests/execute/models/select_many/permission_filter/relationships/object/metadata.json",
    "crates/engine/tests/execute/common_metadata/postgres_connector_ndc_v01_schema.json",
];

const COMPACT_TOOLS: [&str; 3] = ["list_models", "describe_model", "query"];
const SKILLS: &str = "io.modelcontextprotocol/skills";
const GUIDE_URI: &str = "skill://catalog-guide/SKILL.md";
const GUIDE: &str =
    "---\nname: catalog-guide\ndescription: Browse the catalog.\n---\nRead the glossary.\n";

#[test]
#[ignore = "needs FUSE, mcpfs and the Docker services: cargo xtask mcpfs"]
fn per_model_mode_through_mcpfs() {
    let metadata = compose(CHINOOK);
    let roles = [
        RoleCase {
            role: "admin",
            tools: &[
                "query_artist",
                "get_artist_by_artist_id",
                "query_albums",
                "get_albums_by_album_id",
                "query_tracks",
                "get_tracks_by_track_id_opendd",
                "query_genres",
                "get_genres_by_genre_id",
            ],
            // `artist_id` is a flat argument (the source field of `Artist`).
            calls: vec![(
                "query_albums",
                json!({
                    "artist_id": 1,
                    "limit": 3,
                    "fields": ["AlbumId", "Title"],
                    "order_by": [{ "field": "AlbumId", "direction": "desc" }],
                }),
            )],
        },
        RoleCase {
            role: "user_nested_relationship",
            // Only `Tracks`: no tool of a model the role cannot select from.
            tools: &["query_tracks", "get_tracks_by_track_id_opendd"],
            // This role sees only the tracks of artist 2's albums (2 and 3).
            calls: vec![(
                "query_tracks",
                json!({ "album_id": 3, "limit": 5, "fields": ["TrackId_opendd", "Name"] }),
            )],
        },
    ];
    run_mode("per-model", &metadata, "Tracks", &roles);
}

#[test]
#[ignore = "needs FUSE, mcpfs and the Docker services: cargo xtask mcpfs"]
fn compact_mode_through_mcpfs() {
    let shape = Shape::new(50, 10)
        .expect("a preset shape")
        .with_permissions(Permissions::Light);
    let metadata = String::from_utf8(synthetic_supergraph::to_bytes(
        &shape,
        DEFAULT_CONNECTOR_URL,
    ))
    .expect("the generator writes UTF-8");
    // Model 0 is an actor model; odd roles do not see its `name`, and see
    // only the actors of one movie.
    let actors = |fields: &[&str]| {
        let selection: Map<String, Value> = fields
            .iter()
            .map(|field| {
                (
                    (*field).to_owned(),
                    json!({ "field": { "fieldName": field } }),
                )
            })
            .collect();
        json!({ "request": { "version": "v1", "queries": { "actors": { "model": {
            "subgraph": "default",
            "modelName": "Actors0000",
            "orderBy": [{ "operand": { "field": { "fieldName": "id" } }, "direction": "Asc" }],
            "limit": 5,
            "selection": selection,
        } } } } })
    };
    let roles = [
        RoleCase {
            role: "admin",
            tools: &COMPACT_TOOLS,
            calls: vec![
                ("list_models", json!({})),
                ("describe_model", json!({ "model": "Actors0000" })),
                ("query", actors(&["id", "name", "movieId"])),
            ],
        },
        RoleCase {
            role: "role01",
            tools: &COMPACT_TOOLS,
            calls: vec![
                ("list_models", json!({})),
                ("describe_model", json!({ "model": "Actors0000" })),
                ("query", actors(&["id", "movieId"])),
            ],
        },
    ];
    run_mode("compact", &metadata, "Actors0000", &roles);
}

/// `help_gaps` looks for an option's default and allowed values in that
/// option's own block of `--help`, so a nested argument's `default  50`
/// cannot stand in for a top-level one's. Needs no services.
#[test]
fn help_gaps_reads_each_option_in_its_own_block() {
    let help = "\
INPUT SCHEMA
  --fields (optional)  array
    Fields to return; default all.
    items  string
      enum  \"ArtistId\", \"Name\"
  --include (optional)  object
    Albums (optional)  object
      limit (optional)  integer
        default  50
  --limit (optional)  integer
    minimum  0
";
    let tool = ToolInfo {
        name: "query_artist".to_owned(),
        description: "Rows of the Artist model.".to_owned(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "fields": {
                    "type": "array",
                    "description": "Fields to return; default all.",
                    "items": { "type": "string", "enum": ["ArtistId", "Name"] },
                },
                "include": { "type": "object" },
                "limit": { "type": "integer", "default": 50 },
                "offset": { "type": "integer" },
            },
        }),
    };
    assert_eq!(
        help_gaps(help, &tool),
        [
            "Rows of the Artist model.",
            "--limit: default  50",
            "--offset (optional)  integer",
        ]
    );
    assert_eq!(
        option_block(help, "--fields (optional)  array").as_deref(),
        Some(
            "    Fields to return; default all.\n    items  string\n      enum  \"ArtistId\", \"Name\""
        )
    );
}

/// One role of one mode: the tools it must list, in order, and the tool
/// calls made both through rmcp and through the mounted tool scripts.
struct RoleCase {
    role: &'static str,
    tools: &'static [&'static str],
    calls: Vec<(&'static str, Value)>,
}

/// What a role sees, through rmcp or through the mount: tool names, and
/// every resource by URI with its text.
#[derive(Debug, PartialEq)]
struct View {
    tools: BTreeSet<String>,
    resources: BTreeMap<String, String>,
}

impl View {
    fn schema_and_models(&self) -> impl Iterator<Item = (&String, &String)> {
        self.resources.iter().filter(|(uri, _)| {
            uri.as_str() == "mokeql://schema" || uri.starts_with("mokeql://model/")
        })
    }
}

/// One mode's engine, the request log in front of it and the mcpfs binary
/// that mounts it.
struct Stack {
    mode: &'static str,
    runtime: tokio::runtime::Runtime,
    address: SocketAddr,
    log: Log,
    fusefs: PathBuf,
}

fn run_mode(mode: &'static str, metadata: &str, model: &str, roles: &[RoleCase]) {
    let mut graph: Value = serde_json::from_str(metadata).expect("fixture metadata");
    graph["subgraphs"][0]["objects"].as_array_mut().unwrap().extend([
        json!({"kind":"AgentContext","version":"v1","definition":{
            "target":{"model":model},"summary":"One catalog entry."
        }}),
        json!({"kind":"Glossary","version":"v1","definition":{
            "name":"catalog","terms":[{"term":"Entry","definition":"One catalog record."}]
        }}),
        json!({"kind":"AgentPrompt","version":"v1","definition":{
            "name":"catalog-guide","description":"Browse the catalog.",
            "arguments":[{"name":"extra","type":"string","required":false}],
            "template":"---\nname: catalog-guide\ndescription: Browse the catalog.\n---\nRead the glossary.{{extra}}\n",
            "permissions":{"roles":["admin"]}
        }}),
        json!({"kind":"AgentPrompt","version":"v1","definition":{
            "name":"report","description":"Write a report.",
            "arguments":[{"name":"week","type":"string","required":true}],
            "template":"Report for {{week}}.",
            "permissions":{"roles":roles.iter().map(|r|r.role).collect::<Vec<_>>()}
        }}),
    ]);
    let metadata = graph.to_string();
    let fusefs = PathBuf::from(std::env::var_os(MCPFS_FUSEFS).unwrap_or_else(|| {
        panic!("{MCPFS_FUSEFS} must name the mcpfs-fusefs binary; run this test with `cargo xtask mcpfs`")
    }));
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("a tokio runtime");
    let log: Log = Arc::default();
    let address = runtime.block_on(start_engine(&metadata, log.clone()));
    let stack = Stack {
        mode,
        runtime,
        address,
        log,
        fusefs,
    };
    let mut report = Report::new(mode);
    let mut views = Vec::new();
    for case in roles {
        views.push(check_role(&stack, &metadata, case, model, &mut report));
    }
    if let [(first_role, first), rest @ ..] = views.as_slice() {
        for (role, view) in rest {
            report.check(
                view != first,
                format!("{role} sees its own catalog through the mount, not {first_role}'s"),
            );
            // The admin-only guide alone would distinguish the two views.
            report.check(
                view.schema_and_models().ne(first.schema_and_models()),
                format!("{role} and {first_role} have different schema or model files"),
            );
            report.check(
                view.tools.is_subset(&first.tools),
                format!("{role}'s tools are a subset of {first_role}'s"),
            );
        }
    }
    report.finish();
}

/// The checks of one role: rmcp's view first, then the mount's.
fn check_role(
    stack: &Stack,
    metadata: &str,
    case: &RoleCase,
    model: &str,
    report: &mut Report,
) -> (String, View) {
    let role = case.role;
    let token = token(role);
    let reference = stack
        .runtime
        .block_on(Reference::read(stack.address, &token, case));
    let names: Vec<&str> = reference
        .tools
        .iter()
        .map(|tool| tool.name.as_str())
        .collect();
    report.check_or(
        names == case.tools,
        format!(
            "{role}: the engine lists the role's tools: {:?}",
            case.tools
        ),
        || format!("listed {names:?}"),
    );
    stack.log.lock().expect("the request log").clear();

    let mut mount = match Mount::new(
        &stack.fusefs,
        Server::Http {
            address: stack.address,
            token: &token,
        },
        &format!("{}-{role}", stack.mode),
    ) {
        Ok(mount) => mount,
        Err(error) => {
            report.check(false, format!("{role}: mcpfs mounts /mcp: {error}"));
            report_requests(role, &stack.log, report);
            return (role.to_owned(), reference.view);
        }
    };
    report.check(
        true,
        format!("{role}: mcpfs mounts /mcp with a bearer JWT in {BEARER_TOKEN_ENV}"),
    );
    let view = check_mount(&mut mount, case, &reference, model, report);
    drop(mount);
    report_requests(role, &stack.log, report);

    match Mount::new(
        &stack.fusefs,
        Server::Stdio { metadata, role },
        &format!("{}-{role}-stdio", stack.mode),
    ) {
        Ok(mut mount) => {
            report.check(true, format!("{role}: mcpfs mounts mcp-stdio"));
            let stdio = check_mount(&mut mount, case, &reference, model, report);
            report.check(
                stdio == view,
                format!("{role}: stdio and HTTP mounts match"),
            );
        }
        Err(error) => report.check(false, format!("{role}: mcpfs mounts mcp-stdio: {error}")),
    }
    (role.to_owned(), view)
}

// Both transports must match the same rmcp reference, including call results.
fn check_mount(
    mount: &mut Mount,
    case: &RoleCase,
    reference: &Reference,
    model: &str,
    report: &mut Report,
) -> View {
    let role = case.role;
    let tools = mount.root.join("tools");

    // tools/ holds exactly the role's tools.
    let mounted_tools = file_names(&tools);
    report.check_or(
        mounted_tools == reference.view.tools,
        format!(
            "{role}: tools/ matches tools/list, {} tools: {:?}",
            reference.view.tools.len(),
            reference.view.tools
        ),
        || format!("mounted {mounted_tools:?}"),
    );

    // Each tool's --help shows the input schema; the first is printed.
    for (index, tool) in reference.tools.iter().enumerate() {
        match run_tool(&tools.join(&tool.name), &["--help".to_owned()]) {
            Ok(help) => {
                let missing = help_gaps(&help, tool);
                report.check(
                    missing.is_empty(),
                    format!(
                        "{role}: {} --help shows the input schema; missing: {missing:?}",
                        tool.name
                    ),
                );
                for argument in undescribed_arguments(tool) {
                    report.note(&format!(
                        "{role}: {} argument `{argument}` has no description in its schema, so --help has none",
                        tool.name
                    ));
                }
                if index == 0 {
                    println!("--- {role}: {} --help\n{help}---", tool.name);
                }
            }
            Err(error) => report.check(false, format!("{role}: {} --help: {error}", tool.name)),
        }
    }

    // Calls with named options print what tools/call returns.
    for ((tool, arguments), expected) in case.calls.iter().zip(&reference.calls) {
        let options = named_options(arguments);
        let script = tools.join(tool);
        let described = format!("{role}: tools/{tool} {}", options.join(" "));
        match run_tool(&script, &options) {
            Ok(stdout) => {
                let same = match expected {
                    Output::Json(value) => {
                        serde_json::from_str::<Value>(&stdout).ok().as_ref() == Some(value)
                    }
                    Output::Text(text) => {
                        stdout == *text || stdout.strip_suffix('\n') == Some(text)
                    }
                };
                report.check_or(
                    same,
                    format!(
                        "{described} prints what tools/call returns ({} bytes)",
                        stdout.len()
                    ),
                    || format!("mcpfs printed {stdout:?}, tools/call returned {expected:?}"),
                );
            }
            Err(error) => report.check(false, format!("{described}: {error}")),
        }
    }

    // Every listed resource reads as a file, and resources/ holds nothing else.
    let mut resources = BTreeMap::new();
    for (uri, text) in &reference.view.resources {
        let path = resource_path(&mount.root, uri);
        match fs::read_to_string(&path) {
            Ok(read) => {
                report.check(
                    read == *text,
                    format!(
                        "{role}: {uri} reads as {} with the bytes of resources/read ({} bytes, file {} bytes)",
                        path.strip_prefix(&mount.root).unwrap_or(&path).display(),
                        text.len(),
                        read.len()
                    ),
                );
                resources.insert(uri.clone(), read);
            }
            Err(error) => report.check(false, format!("{role}: read {}: {error}", path.display())),
        }
    }
    let resources_dir = mount.root.join("resources");
    let files = files_under(&resources_dir);
    let listed: BTreeSet<String> = reference
        .view
        .resources
        .keys()
        .map(|uri| {
            let path = resource_path(&mount.root, uri);
            path.strip_prefix(&resources_dir)
                .unwrap_or(&path)
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    report.check_or(
        files == listed,
        format!(
            "{role}: resources/ holds the {} listed resources and nothing else",
            reference.view.resources.len()
        ),
        || format!("files {files:?}, expected {listed:?}"),
    );

    report.check(
        resources
            .get(&format!("mokeql://context/{model}"))
            .is_some_and(|text| text.contains("One catalog entry.")),
        format!("{role}: mounted {model} context contains the configured summary"),
    );
    report.check(
        resources
            .get("mokeql://glossary/catalog")
            .is_some_and(|text| text.contains("One catalog record.")),
        format!("{role}: mounted glossary contains Entry"),
    );
    let skills = mount.root.join("skills");
    let expected = if role == "admin" {
        BTreeSet::from(["catalog-guide/SKILL.md".to_owned()])
    } else {
        BTreeSet::new()
    };
    report.check(
        files_under(&skills) == expected,
        format!("{role}: skills/ holds exactly {expected:?}"),
    );
    let guide = fs::read_to_string(skills.join("catalog-guide/SKILL.md"));
    if role == "admin" {
        report.check(
            guide.as_deref().is_ok_and(|text| text == GUIDE)
                && resources.get(GUIDE_URI).is_some_and(|text| text == GUIDE),
            format!(
                "{role}: both guide paths have the expected {} UTF-8 bytes",
                GUIDE.len()
            ),
        );
    } else {
        report.check(
            guide.is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
                && fs::metadata(resource_path(&mount.root, GUIDE_URI))
                    .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
                && !resources.contains_key(GUIDE_URI),
            format!("{role}: no guide via either path"),
        );
    }

    // Diagnose a daemon killed during the reads before Drop unmounts it.
    if let Some(status) = mount
        .child
        .try_wait()
        .expect("infrastructure failure checking the FUSE process")
    {
        check_process_status("mcpfs-fusefs", status);
        report.check(
            false,
            format!("{role}: mcpfs-fusefs exited during the mount ({status})"),
        );
    }
    View {
        tools: mounted_tools,
        resources,
    }
}

/// Prints the requests mcpfs sent for one mount and checks that each POST
/// was answered, all in the 2026-07-28 era (the one mcpfs prefers).
fn report_requests(role: &str, log: &Log, report: &mut Report) {
    let seen = std::mem::take(&mut *log.lock().expect("the request log"));
    println!("--- {role}: requests mcpfs sent to /mcp");
    let mut eras = BTreeSet::new();
    let mut posts = 0;
    let mut refused = Vec::new();
    for request in &seen {
        println!("  {request}");
        if request.http_method == "POST" {
            posts += 1;
            eras.insert(request.era());
            if request.status >= 400 {
                refused.push(request.to_string());
            }
        }
    }
    println!("---");
    let eligible = role == "admin";
    let successful = |method: &str| {
        seen.iter().any(|r| {
            r.method.as_deref() == Some(method)
                && r.mcp_method.as_deref() == Some(method)
                && r.status == 200
                && r.success
        })
    };
    report.check(
        successful("server/discover")
            && seen
                .iter()
                .filter(|r| r.method.as_deref() == Some("server/discover"))
                .all(|r| r.skills == eligible.then(|| json!({"directoryRead":false}))),
        format!("{role}: server/discover skills declaration present = {eligible}"),
    );
    report.check(
        seen.iter()
            .all(|r| r.method.as_deref() != Some("resources/directory/read")),
        format!("{role}: static skills require no directory reads"),
    );
    report.check(
        successful("skills/list") == eligible
            && seen
                .iter()
                .any(|r| r.method.as_deref() == Some("skills/list"))
                == eligible,
        format!("{role}: mcpfs requested and received skills/list = {eligible}"),
    );
    report.check(
        seen.iter().any(|r| r.uri.as_deref() == Some(GUIDE_URI)) == eligible
            && seen
                .iter()
                .filter(|r| r.uri.as_deref() == Some(GUIDE_URI))
                .all(|r| {
                    r.method.as_deref() == Some("resources/read")
                        && r.has_mcp_name
                        && r.status == 200
                        && r.success
                }),
        format!("{role}: mcpfs fetched {GUIDE_URI} = {eligible}"),
    );
    report.check_or(
        posts > 0 && refused.is_empty(),
        format!("{role}: /mcp answered all {posts} POSTs mcpfs sent"),
        || format!("refused {refused:?}"),
    );
    report.check(
        eras.len() == 1 && eras.contains("2026-07-28"),
        format!("{role}: mcpfs spoke 2026-07-28 on every POST: {eras:?}"),
    );
}

/// The reference: what rmcp's 2026-07-28 client gets from `/mcp` with the
/// same token.
struct Reference {
    tools: Vec<ToolInfo>,
    view: View,
    calls: Vec<Output>,
}

struct ToolInfo {
    name: String,
    description: String,
    input_schema: Value,
}

/// What mcpfs prints for a successful call (README, "Tool arguments"):
/// `structuredContent` when present, else a single text block verbatim.
#[derive(Debug)]
enum Output {
    Json(Value),
    Text(String),
}

impl Reference {
    async fn read(address: SocketAddr, token: &str, case: &RoleCase) -> Self {
        let client = connect(address, token).await;
        let listed = client.list_tools(None).await.expect("tools/list");
        let tools: Vec<ToolInfo> = listed
            .tools
            .iter()
            .map(|tool| ToolInfo {
                name: tool.name.to_string(),
                description: tool.description.as_deref().unwrap_or_default().to_owned(),
                input_schema: Value::Object((*tool.input_schema).clone()),
            })
            .collect();
        let mut resources = BTreeMap::new();
        for resource in client
            .list_resources(None)
            .await
            .expect("resources/list")
            .resources
        {
            let read = client
                .read_resource(ReadResourceRequestParams::new(resource.uri.clone()))
                .await
                .unwrap_or_else(|error| panic!("resources/read {}: {error}", resource.uri));
            let [ResourceContents::TextResourceContents { text, .. }] = read.contents.as_slice()
            else {
                panic!("{}: one text content: {read:?}", resource.uri);
            };
            resources.insert(resource.uri.clone(), text.clone());
        }
        let mut calls = Vec::new();
        for (tool, arguments) in &case.calls {
            let Value::Object(arguments) = arguments.clone() else {
                panic!("arguments must be an object");
            };
            let result = client
                .call_tool(CallToolRequestParams::new(*tool).with_arguments(arguments))
                .await
                .unwrap_or_else(|error| panic!("tools/call {tool}: {error}"));
            assert_ne!(result.is_error, Some(true), "{tool}: {result:?}");
            calls.push(
                match (result.structured_content, result.content.as_slice()) {
                    (Some(value), _) => {
                        assert_rows(tool, &value);
                        Output::Json(value)
                    }
                    (None, [block]) => Output::Text(
                        block
                            .as_text()
                            .unwrap_or_else(|| panic!("{tool}: a text block"))
                            .text
                            .clone(),
                    ),
                    (None, content) => panic!("{tool}: no structuredContent and {content:?}"),
                },
            );
        }
        client.cancel().await.expect("close the client");
        let view = View {
            tools: tools.iter().map(|tool| tool.name.clone()).collect(),
            resources,
        };
        Self { tools, view, calls }
    }
}

/// A query's result has rows, so comparing it with the mount's is not vacuous.
fn assert_rows(tool: &str, value: &Value) {
    let rows = value
        .get("rows")
        .or_else(|| value.pointer("/actors/rows"))
        .and_then(Value::as_array);
    assert!(
        rows.is_some_and(|rows| !rows.is_empty()),
        "{tool} returns rows: {value}"
    );
}

async fn connect(address: SocketAddr, token: &str) -> RunningService<RoleClient, ClientConfig> {
    let transport = StreamableHttpClientTransport::from_config(
        StreamableHttpClientTransportConfig::with_uri(format!("http://{address}/mcp"))
            .auth_header(token.to_owned()),
    );
    ClientConfig::default()
        .serve_with_lifecycle(
            transport,
            ClientLifecycleMode::Discover {
                preferred_versions: vec![ProtocolVersion::V_2026_07_28],
            },
        )
        .await
        .expect("rmcp's 2026-07-28 client connects with server/discover")
}

/// The arguments as mcpfs named options: `--name value`, strings as they
/// are, anything else as JSON (README, "Tool arguments").
fn named_options(arguments: &Value) -> Vec<String> {
    let mut options = Vec::new();
    for (name, value) in arguments.as_object().expect("arguments are an object") {
        options.push(format!("--{name}"));
        options.push(match value {
            Value::String(text) => text.clone(),
            other => other.to_string(),
        });
    }
    options
}

/// What `--help` should show of a tool and does not: the tool's description,
/// and for every top-level argument its option line with its type, and in
/// that option's own block its description, its default and its allowed
/// values (`enum`, also of array items). The layout is mcpfs's
/// (`vfs/src/tool/help.rs`): `  --name (optional)  type`, then the
/// option's details indented further.
fn help_gaps(help: &str, tool: &ToolInfo) -> Vec<String> {
    let mut missing = Vec::new();
    for line in tool
        .description
        .lines()
        .filter(|line| !line.trim().is_empty())
    {
        if !help.contains(line.trim()) {
            missing.push(line.trim().to_owned());
        }
    }
    let schema = &tool.input_schema;
    let required: BTreeSet<&str> = schema["required"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    for (name, property) in schema["properties"].as_object().into_iter().flatten() {
        let resolved = resolve(schema, property);
        let status = if required.contains(name.as_str()) {
            "(required)"
        } else {
            "(optional)"
        };
        let heading = match json_type(resolved) {
            Some(kind) => format!("--{name} {status}  {kind}"),
            None => format!("--{name} {status}"),
        };
        let block = option_block(help, &heading);
        if block.is_none() {
            missing.push(heading);
        }
        let block = block.unwrap_or_default();
        let mut expect = |text: String| {
            if !block.contains(&text) {
                missing.push(format!("--{name}: {text}"));
            }
        };
        for described in [property, resolved] {
            if let Some(description) = described["description"].as_str() {
                for line in description.lines().filter(|line| !line.trim().is_empty()) {
                    expect(line.trim().to_owned());
                }
            }
        }
        if let Some(default) = property.get("default") {
            expect(format!("default  {default}"));
        }
        for allowed in [&resolved["enum"], &resolved["items"]["enum"]] {
            for value in allowed.as_array().into_iter().flatten() {
                expect(value.to_string());
            }
        }
    }
    missing
}

/// The details under one option of `--help`: the lines after the one that
/// starts with `heading` (past its indent), up to the next line indented no
/// further than it.
fn option_block(help: &str, heading: &str) -> Option<String> {
    let indent = |line: &str| line.len() - line.trim_start().len();
    let mut lines = help.lines();
    let start = lines
        .by_ref()
        .find(|line| line.trim_start().starts_with(heading))?;
    let depth = indent(start);
    let block: Vec<&str> = lines
        .take_while(|line| line.trim().is_empty() || indent(line) > depth)
        .collect();
    Some(block.join("\n"))
}

/// The top-level arguments whose schema has no description.
fn undescribed_arguments(tool: &ToolInfo) -> Vec<String> {
    let schema = &tool.input_schema;
    schema["properties"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(_, property)| {
            property.get("description").is_none()
                && resolve(schema, property).get("description").is_none()
        })
        .map(|(name, _)| name.clone())
        .collect()
}

/// A property's schema, through a local `$ref` (`#/$defs/<name>`).
fn resolve<'a>(root: &'a Value, property: &'a Value) -> &'a Value {
    property["$ref"]
        .as_str()
        .and_then(|reference| reference.strip_prefix('#'))
        .and_then(|pointer| root.pointer(pointer))
        .unwrap_or(property)
}

/// The JSON type a schema declares, or the one its `enum` values share.
fn json_type(schema: &Value) -> Option<String> {
    if let Some(kind) = schema["type"].as_str() {
        return Some(kind.to_owned());
    }
    let kinds: BTreeSet<&str> = schema["enum"]
        .as_array()?
        .iter()
        .map(|value| match value {
            Value::String(_) => "string",
            Value::Bool(_) => "boolean",
            Value::Number(number) if number.is_i64() || number.is_u64() => "integer",
            Value::Number(_) => "number",
            Value::Null => "null",
            Value::Array(_) => "array",
            Value::Object(_) => "object",
        })
        .collect();
    (kinds.len() == 1).then(|| kinds.into_iter().collect())
}

/// Where mcpfs puts a resource (README, "Files and names"; `uri_path` in
/// `vfs/src/tree.rs`): `resources/<scheme>/<authority>/<path>...`, each
/// component percent-encoded but for ASCII letters, digits, `_`, `-` and
/// `.`; a resource that is also a parent keeps its bytes in `~value`.
fn resource_path(root: &Path, uri: &str) -> PathBuf {
    let (scheme, rest) = uri.split_once("://").expect("a hierarchical URI");
    let mut path = root.join("resources").join(component(scheme));
    for segment in rest.split('/') {
        path.push(component(segment));
    }
    if path.is_dir() {
        path.push("~value");
    }
    path
}

fn component(segment: &str) -> String {
    let mut out = String::new();
    for byte in segment.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.') {
            out.push(char::from(byte));
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

fn file_names(dir: &Path) -> BTreeSet<String> {
    fs::read_dir(dir)
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default()
}

/// Every file under `dir`, relative to it.
fn files_under(dir: &Path) -> BTreeSet<String> {
    let mut files = BTreeSet::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(next) = pending.pop() {
        for entry in fs::read_dir(&next)
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
        {
            let path = entry.path();
            if path.is_dir() {
                pending.push(path);
            } else {
                files.insert(
                    path.strip_prefix(dir)
                        .unwrap_or(&path)
                        .to_string_lossy()
                        .into_owned(),
                );
            }
        }
    }
    files
}

/// Runs a mounted tool script, with a deadline (mcpfs itself cancels a call
/// after five seconds without a response); its standard output when it
/// succeeds.
fn run_tool(script: &Path, arguments: &[String]) -> Result<String, String> {
    let output = Command::new("timeout")
        .arg("60")
        .arg(script)
        .args(arguments)
        .stdin(Stdio::null())
        .output()
        .unwrap_or_else(|error| panic!("infrastructure failure starting timeout: {error}"));
    check_process_status("mounted tool", output.status);
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    if output.status.success() {
        Ok(stdout)
    } else {
        Err(format!(
            "{} exited with {}: stdout {stdout:?}, stderr {:?}",
            script.display(),
            output.status,
            String::from_utf8_lossy(&output.stderr)
        ))
    }
}

fn check_process_status(program: &str, status: std::process::ExitStatus) {
    assert!(
        !matches!(status.code(), None | Some(137)),
        "infrastructure failure: {program} terminated by signal or OOM ({status})"
    );
}

/// An mcpfs FUSE mount of one server, unmounted when dropped.
struct Mount {
    base: PathBuf,
    root: PathBuf,
    child: Child,
}

#[derive(Clone, Copy)]
enum Server<'a> {
    Http { address: SocketAddr, token: &'a str },
    Stdio { metadata: &'a str, role: &'a str },
}

impl Mount {
    fn new(fusefs: &Path, server: Server<'_>, name: &str) -> Result<Self, String> {
        let base = std::env::temp_dir().join(format!("mokeql-mcpfs-{}-{name}", std::process::id()));
        let root = base.join("mnt");
        fs::create_dir_all(&root).expect("infrastructure failure creating the mount point");
        let log = base.join("mcpfs.log");
        let output = fs::File::create(&log).expect("infrastructure failure creating the mount log");
        let errors = output
            .try_clone()
            .expect("infrastructure failure opening the mount log");
        let mut command = Command::new(fusefs);
        command.arg("mount");
        match server {
            Server::Http { address, token } => {
                command
                    .arg(format!("http://{address}/mcp"))
                    .arg(&root)
                    .env(BEARER_TOKEN_ENV, token);
            }
            Server::Stdio { metadata, role } => {
                let path = base.join("metadata.json");
                let auth = base.join("auth.json");
                fs::write(&path, metadata)
                    .expect("infrastructure failure writing fixture metadata");
                fs::write(
                    &auth,
                    json!({
                        "version": "v4",
                        "definition": {"mode": {"noAuth": {"role": role, "sessionVariables": {}}}}
                    })
                    .to_string(),
                )
                .expect("infrastructure failure writing fixture auth config");
                command
                    .arg("stdio://")
                    .arg(&root)
                    .args([
                        "--",
                        env!("CARGO_BIN_EXE_mokeql"),
                        "mcp-stdio",
                        "--metadata-path",
                    ])
                    .arg(path)
                    .arg("--authn-config-path")
                    .arg(auth)
                    .args(["--role", role]);
            }
        }
        let child = command
            .stdin(Stdio::null())
            .stdout(output)
            .stderr(errors)
            .spawn()
            .unwrap_or_else(|error| {
                panic!("infrastructure failure starting mcpfs-fusefs: {error}")
            });
        let mut mount = Self { base, root, child };
        let started = Instant::now();
        loop {
            if is_mounted(&mount.root) {
                println!("{name}: mounted in {} ms", started.elapsed().as_millis());
                return Ok(mount);
            }
            if let Some(status) = mount
                .child
                .try_wait()
                .expect("infrastructure failure checking the FUSE process")
            {
                check_process_status("mcpfs-fusefs", status);
                return Err(format!(
                    "mcpfs-fusefs exited with {status} before mounting: {}",
                    fs::read_to_string(&log).unwrap_or_default()
                ));
            }
            if started.elapsed() > MOUNT_TIMEOUT {
                return Err(format!(
                    "not mounted after {MOUNT_TIMEOUT:?}: {}",
                    fs::read_to_string(&log).unwrap_or_default()
                ));
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

impl Drop for Mount {
    fn drop(&mut self) {
        if is_mounted(&self.root) {
            let unmounted = Command::new("fusermount3")
                .arg("-u")
                .arg("--")
                .arg(&self.root)
                .status()
                .is_ok_and(|status| status.success());
            if !unmounted {
                let _ = Command::new("fusermount3")
                    .arg("-uz")
                    .arg("--")
                    .arg(&self.root)
                    .status();
            }
        }
        let deadline = Instant::now() + Duration::from_secs(10);
        while matches!(self.child.try_wait(), Ok(None)) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
        let log = fs::read_to_string(self.base.join("mcpfs.log")).unwrap_or_default();
        if !log.trim().is_empty() {
            println!("--- mcpfs-fusefs output\n{log}---");
        }
        let _ = fs::remove_dir_all(&self.base);
    }
}

/// Whether `dir` is a mount point (`/proc/self/mounts`).
fn is_mounted(dir: &Path) -> bool {
    let dir = dir.to_string_lossy();
    fs::read_to_string("/proc/self/mounts").is_ok_and(|mounts| {
        mounts
            .lines()
            .any(|line| line.split(' ').nth(1) == Some(dir.as_ref()))
    })
}

/// Every check of a test, printed as it is made; the test fails at the end
/// if any failed, so one run shows them all.
struct Report {
    mode: String,
    failed: Vec<String>,
    passed: usize,
    notes: usize,
}

impl Report {
    fn new(mode: &str) -> Self {
        Self {
            mode: mode.to_owned(),
            failed: Vec::new(),
            passed: 0,
            notes: 0,
        }
    }

    fn check(&mut self, ok: bool, what: String) {
        self.check_or(ok, what, String::new);
    }

    /// A check whose `detail` (long: outputs, listings) is shown only when
    /// it fails.
    fn check_or(&mut self, ok: bool, what: String, detail: impl FnOnce() -> String) {
        if ok {
            self.passed += 1;
            println!("ok: {what}");
        } else {
            let detail = detail();
            let what = if detail.is_empty() {
                what
            } else {
                format!("{what}: {detail}")
            };
            println!("FAILED: {what}");
            self.failed.push(what);
        }
    }

    /// Something worth recording that is not a failure.
    fn note(&mut self, what: &str) {
        self.notes += 1;
        println!("note: {what}");
    }

    fn finish(self) {
        println!(
            "{} mode: {} checks passed, {} failed, {} notes",
            self.mode,
            self.passed,
            self.failed.len(),
            self.notes
        );
        assert!(
            self.failed.is_empty(),
            "{} mode: {} checks failed:\n{}",
            self.mode,
            self.failed.len(),
            self.failed.join("\n")
        );
    }
}

/// One request the recording layer saw.
#[derive(Debug)]
struct Seen {
    http_method: String,
    path: String,
    /// The JSON-RPC method of the body.
    method: Option<String>,
    uri: Option<String>,
    skills: Option<Value>,
    success: bool,
    mcp_method: Option<String>,
    protocol_version: Option<String>,
    has_mcp_name: bool,
    status: u16,
}

impl Seen {
    /// 2026-07-28 when the request carries its headers, else the legacy era
    /// (as `/mcp` itself decides; CONTEXT.md, "Dual-era").
    fn era(&self) -> &'static str {
        if self.mcp_method.is_some() && self.protocol_version.as_deref() == Some("2026-07-28") {
            "2026-07-28"
        } else {
            "legacy (2025-11-25)"
        }
    }
}

impl std::fmt::Display for Seen {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let or_none = |value: &Option<String>| value.clone().unwrap_or_else(|| "-".to_owned());
        write!(
            f,
            "{} {} {} [MCP-Protocol-Version {}, Mcp-Method {}, Mcp-Name {}] -> {}",
            self.http_method,
            self.path,
            or_none(&self.method),
            or_none(&self.protocol_version),
            or_none(&self.mcp_method),
            if self.has_mcp_name { "yes" } else { "no" },
            self.status
        )
    }
}

type Log = Arc<Mutex<Vec<Seen>>>;

/// Records each request to `/mcp` and its status, passing the body on
/// unchanged.
async fn record(State(log): State<Log>, request: Request, next: Next) -> Response {
    if request.uri().path() != "/mcp" {
        return next.run(request).await;
    }
    let (parts, body) = request.into_parts();
    let bytes = axum::body::to_bytes(body, usize::MAX)
        .await
        .unwrap_or_default();
    let header = |name: &str| {
        parts
            .headers
            .get(name)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned)
    };
    let body: Value = serde_json::from_slice(&bytes).unwrap_or_default();
    let mut seen = Seen {
        http_method: parts.method.to_string(),
        path: parts.uri.path().to_owned(),
        method: body["method"].as_str().map(str::to_owned),
        uri: body["params"]["uri"].as_str().map(str::to_owned),
        skills: None,
        success: false,
        mcp_method: header("mcp-method"),
        protocol_version: header("mcp-protocol-version"),
        has_mcp_name: parts.headers.contains_key("mcp-name"),
        status: 0,
    };
    let response = next
        .run(Request::from_parts(parts, Body::from(bytes)))
        .await;
    seen.status = response.status().as_u16();
    let response = if matches!(
        seen.method.as_deref(),
        Some("server/discover" | "skills/list")
    ) || seen.uri.as_deref() == Some(GUIDE_URI)
    {
        let (parts, body) = response.into_parts();
        let bytes = axum::body::to_bytes(body, usize::MAX)
            .await
            .expect("response bytes");
        let json: Value = serde_json::from_slice(&bytes).unwrap_or_default();
        let result = &json["result"];
        seen.success = json.get("error").is_none()
            && match seen.method.as_deref() {
                Some("server/discover") => result["capabilities"].is_object(),
                Some("skills/list") => result["skills"].as_array().is_some_and(|skills| {
                    skills.len() == 1
                        && skills[0]["uri"] == GUIDE_URI
                        && skills[0]["resources"][0]["uri"] == GUIDE_URI
                }),
                Some("resources/read") => {
                    result["contents"][0]["uri"] == GUIDE_URI
                        && result["contents"][0]["text"] == GUIDE
                }
                _ => false,
            };
        seen.skills = result["capabilities"]["extensions"].get(SKILLS).cloned();
        Response::from_parts(parts, Body::from(bytes))
    } else {
        response
    };
    log.lock().expect("the request log").push(seen);
    response
}

/// The subgraphs of `files` (relative to the repository root), composed in
/// order.
fn compose(files: &[&str]) -> String {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut version = Value::Null;
    let mut subgraphs = Vec::new();
    for file in files {
        let document: Value = serde_json::from_str(
            &fs::read_to_string(root.join(file)).expect("read a metadata file"),
        )
        .expect("metadata is JSON");
        version = document["version"].clone();
        subgraphs.extend(document["subgraphs"].as_array().expect("subgraphs").clone());
    }
    json!({ "version": version, "subgraphs": subgraphs }).to_string()
}

/// The engine's routes with `/mcp` merged as `main.rs` merges it, under JWT
/// auth, with the MCP settings' defaults (`tool_mode: auto`), behind the
/// recording layer.
async fn start_engine(metadata: &str, log: Log) -> SocketAddr {
    let state = engine::EngineState::from_metadata(
        metadata,
        &jwt_config(),
        &metadata_resolve::configuration::Configuration::default(),
        engine_types::ExposeInternalErrors::Expose,
        mokeql_brand::AUTH_MODE_HEADER.to_lowercase(),
        30 * 1024 * 1024,
    )
    .expect("build the engine state");
    let app = engine::get_base_routes(state.clone(), 10 * 1024 * 1024)
        .merge(engine::get_mcp_route(state, &[], 10 * 1024 * 1024))
        .layer(axum::middleware::from_fn_with_state(log, record));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind the engine");
    let address = listener.local_addr().expect("engine address");
    tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
    });
    address
}

fn jwt_config() -> String {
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
            }
        }
    })
    .to_string()
}

/// A test-only JWT whose only role is `role`.
fn token(role: &str) -> String {
    let claims = json!({
        "sub": "1",
        "iat": 1_700_000_000_u64,
        "exp": 4_102_444_800_u64,
        "claims": {
            (mokeql_brand::JWT_DEFAULT_ROLE_CLAIM): role,
            (mokeql_brand::JWT_ALLOWED_ROLES_CLAIM): [role],
        },
    });
    encode(
        &Header::default(),
        &claims,
        &EncodingKey::from_secret(JWT_KEY.as_bytes()),
    )
    .expect("the test JWT encodes")
}
