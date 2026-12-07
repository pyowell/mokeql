//! The docker-compose services that run the custom connector are built from
//! this repository, never pulled from a registry ([#20]). Offline: they read
//! the compose files at the repository root.
//!
//! [#20]: https://github.com/pyowell/mokeql/issues/20

use std::fs;
use std::path::{Path, PathBuf};

/// The image upstream published the NDC v0.1 custom connector as.
const UPSTREAM_IMAGE: &str = "ghcr.io/hasura/v3-custom-connector";

/// The only image name a built service may carry: a local tag that no
/// registry serves, so compose builds the image instead of pulling it.
const LOCAL_TAG_PREFIX: &str = "build.internal/";

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("xtask lives one level below the repository root")
        .to_path_buf()
}

/// The compose files at the repository root: every `*.yaml` and `*.yml`.
fn compose_files() -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = fs::read_dir(repo_root())
        .expect("read the repository root")
        .map(|entry| entry.expect("read a root entry").path())
        .filter(|path| {
            path.is_file()
                && path
                    .extension()
                    .is_some_and(|ext| ext == "yaml" || ext == "yml")
        })
        .collect();
    files.sort();
    files
}

/// A service of a compose file: its name and the lines of its body.
struct Service {
    name: String,
    body: Vec<String>,
}

impl Service {
    /// The value of a key directly under the service, if it has one.
    fn key(&self, key: &str) -> Option<&str> {
        let prefix = format!("{key}:");
        self.body.iter().find_map(|line| {
            let trimmed = line.trim_start();
            if line.len() - trimmed.len() != 4 {
                return None;
            }
            trimmed.strip_prefix(&prefix).map(str::trim)
        })
    }
}

/// The services under the top-level `services:` key, read by indentation
/// (two spaces per level, as the repository's compose files are written).
fn services(yaml: &str) -> Vec<Service> {
    let mut services: Vec<Service> = Vec::new();
    let mut in_services = false;
    for line in yaml.lines() {
        let trimmed = line.trim_start();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let indent = line.len() - trimmed.len();
        if indent == 0 {
            in_services = trimmed == "services:";
        } else if in_services && indent == 2 {
            let name = trimmed
                .strip_suffix(':')
                .expect("a service name ends with a colon");
            services.push(Service {
                name: name.to_string(),
                body: Vec::new(),
            });
        } else if in_services && let Some(service) = services.last_mut() {
            service.body.push(line.to_string());
        }
    }
    services
}

#[test]
fn no_compose_file_pulls_the_upstream_custom_connector_image() {
    let files = compose_files();
    assert!(
        files.iter().any(|f| f.ends_with("docker-compose.yaml")),
        "docker-compose.yaml not found among {files:?}"
    );
    for file in files {
        let text = fs::read_to_string(&file).expect("read a compose file");
        assert!(
            !text.contains(UPSTREAM_IMAGE),
            "{} references {UPSTREAM_IMAGE}; build the connector from this repository instead",
            file.display()
        );
    }
}

#[test]
fn every_custom_connector_service_is_built_here() {
    let text = fs::read_to_string(repo_root().join("docker-compose.yaml"))
        .expect("read docker-compose.yaml");
    let connectors: Vec<Service> = services(&text)
        .into_iter()
        .filter(|s| s.name.starts_with("custom_connector"))
        .collect();
    let names: Vec<&str> = connectors.iter().map(|s| s.name.as_str()).collect();
    for expected in [
        "custom_connector",
        "custom_connector_no_relationships",
        "custom_connector_ndc_v01",
    ] {
        assert!(
            names.contains(&expected),
            "service {expected} not found in docker-compose.yaml (found {names:?})"
        );
    }
    for service in &connectors {
        assert!(
            service.key("build").is_some(),
            "service {} has no `build`, so compose would pull its image",
            service.name
        );
        if let Some(image) = service.key("image") {
            assert!(
                image.starts_with(LOCAL_TAG_PREFIX),
                "service {} names image {image}; only a local {LOCAL_TAG_PREFIX} tag may sit next to `build`",
                service.name
            );
        }
    }
}

#[test]
fn services_reads_names_and_direct_keys() {
    let yaml = "\
# comment
services:
  one:
    build:
      dockerfile: one.Dockerfile
    image: build.internal/one:ci

  two:
    # comment
    image: example/two:1
    environment:
      image: not-a-direct-key
volumes:
  data:
";
    let parsed = services(yaml);
    let names: Vec<&str> = parsed.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, ["one", "two"]);
    assert_eq!(parsed[0].key("build"), Some(""));
    assert_eq!(parsed[0].key("image"), Some("build.internal/one:ci"));
    assert_eq!(parsed[1].key("build"), None);
    assert_eq!(parsed[1].key("image"), Some("example/two:1"));
}
