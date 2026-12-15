use anyhow::{Result, ensure};
use forest_manifest::native_asset::{allowed_path, zip_path};

use super::config;

const METADATA: &str = "forest/config.json";

pub(super) fn check_metadata(path: &str) -> Result<()> {
    let tail = &path.as_bytes()[path.len().saturating_sub(METADATA.len())..];
    ensure!(
        !tail.eq_ignore_ascii_case(METADATA.as_bytes()),
        "reserved deployment metadata: {path:?}"
    );
    Ok(())
}

pub(super) fn asset(path: &str) -> bool {
    zip_path(path)
        || !config(path)
            && [
                ".yaml", ".yml", ".json", ".xml", ".txt", ".tpl", ".sql", ".csv", ".sh",
            ]
            .iter()
            .any(|suffix| path.ends_with(suffix))
            && allowed_path(path)
}

fn recovery(path: &str) -> bool {
    matches!(path, "restore_override.tf" | "restore_backend_override.tf")
        || (path.starts_with("restore_imports") && !path.contains('/'))
        || path.starts_with("restore/testdata/")
}

fn configuration(path: &str, adoption: bool) -> Result<bool> {
    if recovery(path) {
        ensure!(adoption, "remove recovery files before adoption: {path:?}");
        return Ok(false);
    }
    if path.split('/').any(|part| part == ".terraform") {
        return Ok(false);
    }
    // Skipping a directory for privacy must not silently drop an independent root.
    ensure!(
        allowed_path(path),
        "refusing unsafe Terraform source path: {path:?}"
    );
    Ok(true)
}

pub(super) fn automatic(path: &str, adoption: bool) -> Result<bool> {
    if config(path) {
        return configuration(path, adoption);
    }
    if !path.ends_with(".tftpl") && path.rsplit('/').next() != Some(".terraform.lock.hcl") {
        return Ok(false);
    }
    if allowed_path(path) {
        return Ok(true);
    }
    ensure!(
        path.starts_with("restore/")
            || path.starts_with("secure/")
            || path.starts_with('.')
            || path.contains("/."),
        "refusing unsafe Terraform source path: {path:?}"
    );
    Ok(false)
}
