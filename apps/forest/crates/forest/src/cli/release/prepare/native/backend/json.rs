use anyhow::{Context, Result, ensure};

use super::Backends;
use shape::Json;

mod shape;
#[cfg(test)]
mod tests;

impl Backends {
    pub(super) fn inspect_json(&mut self, path: &str, text: &str, overlay: bool) -> Result<()> {
        let doc: Json = serde_json::from_str(text)
            .map_err(|_| anyhow::anyhow!("invalid JSON configuration or duplicate member"))?;
        let doc = doc.object().context("expected a configuration object")?;
        if doc.contains_key("import") {
            self.record_import(path, overlay)?;
        }
        if overlay && let Some(resources) = doc.get("resource") {
            check_resources(resources, 2)?;
        }
        let Some(tf) = doc.get("terraform") else {
            return Ok(());
        };
        let tf = tf.object().context("put backend migration blocks in HCL")?;
        if tf.contains_key("backend") || tf.contains_key("cloud") {
            ensure!(!path.contains('/'), "backend in a child module");
        }
        ensure!(
            !tf.contains_key("cloud"),
            "put backend migration blocks in HCL"
        );
        if let Some(backend) = tf.get("backend") {
            ensure!(empty_http(backend), "expected a single empty HTTP backend");
            self.add_http(overlay)?;
        }
        Ok(())
    }
}

fn empty_http(backend: &Json) -> bool {
    let Some(map) = backend.object() else {
        return false;
    };
    map.len() == 1 && matches!(map.get("http"), Some(Json::Object(body)) if body.is_empty())
}

// HCL JSON permits arrays of objects at both label levels and at the block body.
fn check_resources(value: &Json, labels_left: usize) -> Result<()> {
    if let Json::Array(items) = value {
        return items
            .iter()
            .try_for_each(|v| check_resources(v, labels_left));
    }
    let body = value.object().context("expected a resource object")?;
    if labels_left > 0 {
        return body
            .values()
            .try_for_each(|v| check_resources(v, labels_left - 1));
    }
    if let Some(lifecycle) = body.get("lifecycle") {
        check_lifecycle(lifecycle)?;
    }
    Ok(())
}

fn check_lifecycle(value: &Json) -> Result<()> {
    if let Json::Array(items) = value {
        return items.iter().try_for_each(check_lifecycle);
    }
    let body = value.object().context("expected a lifecycle object")?;
    if let Some(changes) = body.get("ignore_changes") {
        ensure!(
            matches!(changes, Json::Array(items) if !items.iter().any(|v| matches!(v, Json::Wildcard))),
            "remove staged ignore_changes = all; retain only reviewed attributes"
        );
    }
    Ok(())
}
