use std::collections::BTreeSet;

use anyhow::{Result, bail, ensure};

mod json;
#[cfg(test)]
mod tests;

#[derive(Default)]
pub(super) struct Backends {
    configurations: BTreeSet<(String, bool)>,
    legacy: bool,
    http: bool,
    override_http: bool,
    pub(super) import_files: Vec<String>,
}

impl Backends {
    pub(super) fn inspect(&mut self, path: &str, text: &str) -> Result<()> {
        if !super::source::config(path) {
            return Ok(());
        }
        // OpenTofu discards .tf in favour of .tofu before applying overrides.
        // JSON has its own pairs, and the adoption override arrives after Git files.
        let json = path.strip_suffix(".json");
        let (stem, _) = json.unwrap_or(path).rsplit_once('.').unwrap();
        ensure!(
            self.configurations
                .insert((stem.to_owned(), json.is_some())),
            "remove the shadowed configuration; keep only one .tf or .tofu file per format"
        );
        let overlay = super::source::is_override(path);
        if json.is_some() {
            return self.inspect_json(path, text, overlay);
        }
        // HCL diagnostics can quote the source, including values from a recovery import.
        let body: hcl::Body = text
            .parse()
            .map_err(|_| anyhow::anyhow!("invalid HCL configuration"))?;
        if body.blocks().any(|b| b.identifier() == "import") {
            self.record_import(path, overlay)?;
        }
        for block in body.blocks() {
            match block.identifier() {
                "resource" if overlay => check_lifecycle(block)?,
                "terraform" => self.inspect_terraform(block, !path.contains('/'), overlay)?,
                _ => {}
            }
        }
        Ok(())
    }

    fn inspect_terraform(&mut self, block: &hcl::Block, root: bool, overlay: bool) -> Result<()> {
        ensure!(
            block.labels().is_empty(),
            "terraform blocks cannot have labels"
        );
        for b in block.body().blocks() {
            if !matches!(b.identifier(), "backend" | "cloud") {
                continue;
            }
            ensure!(root, "backend in a child module");
            if matches!((b.identifier(), b.labels()), ("backend", [label]) if label.as_str() == "http")
                && b.body().iter().next().is_none()
            {
                self.add_http(overlay)?;
            } else if !overlay && !self.legacy && workspace_only(b) {
                self.legacy = true;
            } else {
                bail!(
                    "remove local, conflicting or configured backends; Forest requires an empty HTTP backend"
                );
            }
        }
        Ok(())
    }

    fn record_import(&mut self, path: &str, overlay: bool) -> Result<()> {
        ensure!(!overlay, "remove imports from backend overrides");
        // Production roots retain historical imports alongside their declarations.
        // Surface them for review without copying any import IDs into the manifest.
        self.import_files.push(path.to_owned());
        Ok(())
    }

    fn add_http(&mut self, overlay: bool) -> Result<()> {
        ensure!(!self.http, "conflicting HTTP backends");
        self.http = true;
        self.override_http = overlay;
        Ok(())
    }

    pub(super) fn require_http(&self) -> Result<()> {
        ensure!(
            self.http && (!self.legacy || self.override_http),
            "replace cloud/remote with a single empty HTTP backend, directly or in an override"
        );
        Ok(())
    }
}

fn workspace_only(block: &hcl::Block) -> bool {
    let cloud = match (block.identifier(), block.labels()) {
        ("cloud", []) => true,
        ("backend", [label]) if label.as_str() == "remote" => false,
        _ => return false,
    };
    let mut attrs = block.body().attributes();
    let mut blocks = block.body().blocks();
    attrs
        .next()
        .is_none_or(|a| a.key() == "organization" && literal(a.expr()))
        && attrs.next().is_none()
        && blocks.next().is_none_or(|b| valid_workspaces(b, cloud))
        && blocks.next().is_none()
}

fn literal(expr: &hcl::Expression) -> bool {
    matches!(expr, hcl::Expression::String(s) if !s.trim().is_empty())
}

fn valid_workspaces(block: &hcl::Block, cloud: bool) -> bool {
    if block.identifier() != "workspaces" || !block.labels().is_empty() {
        return false;
    }
    let mut body = block.body().iter();
    let Some(attr) = body.next().and_then(hcl::Structure::as_attribute) else {
        return false;
    };
    body.next().is_none()
        && match (cloud, attr.key(), attr.expr()) {
            (_, "name", value) | (false, "prefix", value) => literal(value),
            (true, "tags", hcl::Expression::Array(tags)) => {
                !tags.is_empty() && tags.iter().all(literal)
            }
            _ => false,
        }
}

fn check_lifecycle(resource: &hcl::Block) -> Result<()> {
    for lifecycle in resource
        .body()
        .blocks()
        .filter(|b| b.identifier() == "lifecycle")
    {
        ensure!(
            !lifecycle
                .body()
                .attributes()
                .any(|a| a.key() == "ignore_changes" && !reviewed_changes(a.expr())),
            "remove staged ignore_changes = all; retain only reviewed attributes"
        );
    }
    Ok(())
}

fn reviewed_changes(mut expr: &hcl::Expression) -> bool {
    while let hcl::Expression::Parenthesis(inner) = expr {
        expr = inner;
    }
    matches!(expr, hcl::Expression::Array(items) if !items.iter().any(|item| {
        matches!(item, hcl::Expression::String(s) if s == "*")
    }))
}
