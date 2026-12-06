//! Composing the engine's metadata from several OpenDD files, the way the
//! engine's own tests add the connector links of
//! `crates/engine/tests/execute/common_metadata/` to a test's metadata: the
//! subgraphs of every file, in order, under one version.

use anyhow::{Context, bail, ensure};
use serde_json::{Map, Value};

/// One metadata document holding the subgraphs of every input in order. All
/// inputs must be objects with the same `version` and a `subgraphs` array;
/// `flags`, when given more than once, must be the same everywhere.
pub fn compose(inputs: &[Value]) -> anyhow::Result<Value> {
    let mut version: Option<&Value> = None;
    let mut flags: Option<&Value> = None;
    let mut subgraphs = Vec::new();
    for (i, input) in inputs.iter().enumerate() {
        let object = input
            .as_object()
            .with_context(|| format!("metadata input {i} is not an object"))?;
        for key in object.keys() {
            ensure!(
                matches!(key.as_str(), "version" | "subgraphs" | "flags"),
                "metadata input {i} has a top-level {key:?}, which cannot be composed"
            );
        }
        let this_version = object
            .get("version")
            .with_context(|| format!("metadata input {i} has no version"))?;
        match version {
            None => version = Some(this_version),
            Some(v) if v == this_version => {}
            Some(v) => bail!("metadata input {i} is version {this_version}, not {v}"),
        }
        if let Some(this_flags) = object.get("flags") {
            match flags {
                None => flags = Some(this_flags),
                Some(f) if f == this_flags => {}
                Some(_) => bail!("metadata input {i} has different flags"),
            }
        }
        let these = object
            .get("subgraphs")
            .and_then(Value::as_array)
            .with_context(|| format!("metadata input {i} has no subgraphs array"))?;
        subgraphs.extend(these.iter().cloned());
    }
    let version = version.context("no metadata inputs")?;
    let mut out = Map::new();
    out.insert("version".into(), version.clone());
    if let Some(flags) = flags {
        out.insert("flags".into(), flags.clone());
    }
    out.insert("subgraphs".into(), Value::Array(subgraphs));
    Ok(Value::Object(out))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn subgraphs_are_concatenated_in_order() {
        let a = json!({"version": "v2", "subgraphs": [{"name": "default", "objects": [1]}]});
        let b = json!({"version": "v2", "subgraphs": [{"name": "default", "objects": [2]}, {"name": "x", "objects": []}]});
        assert_eq!(
            compose(&[a, b]).unwrap(),
            json!({"version": "v2", "subgraphs": [
                {"name": "default", "objects": [1]},
                {"name": "default", "objects": [2]},
                {"name": "x", "objects": []}
            ]})
        );
    }

    #[test]
    fn flags_are_kept_once() {
        let a = json!({"version": "v3", "flags": {"f": true}, "subgraphs": []});
        let b = json!({"version": "v3", "subgraphs": []});
        let c = json!({"version": "v3", "flags": {"f": true}, "subgraphs": []});
        assert_eq!(
            compose(&[a, b, c]).unwrap(),
            json!({"version": "v3", "flags": {"f": true}, "subgraphs": []})
        );
    }

    #[test]
    fn what_cannot_be_composed_is_refused() {
        let ok = json!({"version": "v2", "subgraphs": []});
        for bad in [
            json!([]),
            json!({"subgraphs": []}),
            json!({"version": "v3", "subgraphs": []}),
            json!({"version": "v2"}),
            json!({"version": "v2", "subgraphs": {}}),
            json!({"version": "v2", "subgraphs": [], "supergraph": {}}),
        ] {
            assert!(
                compose(&[ok.clone(), bad.clone()]).is_err(),
                "{bad} was accepted"
            );
        }
        assert!(compose(&[]).is_err());
        let a = json!({"version": "v3", "flags": {"f": true}, "subgraphs": []});
        let b = json!({"version": "v3", "flags": {"f": false}, "subgraphs": []});
        assert!(compose(&[a, b]).is_err());
    }
}
