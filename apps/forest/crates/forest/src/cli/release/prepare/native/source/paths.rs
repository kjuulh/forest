use anyhow::{Result, ensure};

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

pub(super) fn allowed(path: &str) -> bool {
    if path == super::super::CUE || path.ends_with(METADATA) {
        return false;
    }
    let mut parts = path.rsplit('/');
    let file = parts.next().unwrap();
    (file == ".terraform.lock.hcl" || safe_part(file)) && parts.all(safe_part)
}

fn safe_part(part: &str) -> bool {
    if part.is_empty()
        || part.starts_with('.')
        || part.ends_with(['.', ' ', '~'])
        || part.contains(['\\', ':'])
        || part.chars().any(char::is_control)
    {
        return false;
    }
    let name = part.to_ascii_lowercase();
    !reserved(&name) && !name.split('.').skip(1).any(private_extension)
}

fn private_extension(ext: &str) -> bool {
    matches!(
        ext,
        "tfvars"
            | "tfstate"
            | "tfplan"
            | "plan"
            | "backup"
            | "pem"
            | "p12"
            | "key"
            | "pfx"
            | "kubeconfig"
            | "tfrc"
            | "env"
    )
}

fn reserved(name: &str) -> bool {
    matches!(
        name,
        "restore"
            | "secure"
            | "node_modules"
            | "target"
            | "vendor"
            | "credentials"
            | "plan"
            | "terraform.rc"
            | "tofu.rc"
    ) || ["restore_imports", "crash.", "crash-", "credentials."]
        .iter()
        .any(|prefix| name.starts_with(prefix))
}

pub(super) fn asset(path: &str) -> bool {
    !config(path)
        && [
            ".yaml", ".yml", ".json", ".xml", ".txt", ".tpl", ".sql", ".csv", ".sh",
        ]
        .iter()
        .any(|suffix| path.ends_with(suffix))
        && allowed(path)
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
        allowed(path),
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
    if allowed(path) {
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
