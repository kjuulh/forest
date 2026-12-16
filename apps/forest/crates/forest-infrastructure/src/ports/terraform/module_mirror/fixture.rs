use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

use serde_json::{Value, json};
use tempfile::TempDir;
use uuid::Uuid;

use super::stage_normal_modules;

pub(super) const DESTINATION: Uuid = Uuid::from_u128(1);

fn bundle(catalog: &TempDir) -> PathBuf {
    catalog.path().join(DESTINATION.to_string())
}

pub(super) const V1: &str =
    "git::https://github.com/example/widgets.git//modules/widget?ref=widget/v1";
pub(super) const V2: &str =
    "git::https://github.com/example/widgets.git//modules/widget?ref=widget/v2";
pub(super) const REGISTRY: &str = r#"module "nested" {
  version = "2.0.0"
  source = "example/network/aws"
}
"#;

fn run(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(dir)
        .env_clear()
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_ALLOW_PROTOCOL", "file")
        .args([
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", output.stderr);
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

pub(super) fn fixture(nested: &str) -> (TempDir, Value) {
    let root = tempfile::tempdir().unwrap();
    let dir = bundle(&root);
    fs::create_dir(&dir).unwrap();
    let dir = dir.as_path();
    run(dir, &["init", "--quiet", "--template="]);
    fs::create_dir_all(dir.join("modules/widget")).unwrap();
    fs::write(dir.join("modules/widget/nested.tf"), nested).unwrap();
    fs::write(dir.join("modules/unapproved"), "not part of this module").unwrap();
    fs::write(dir.join("modules/widget/asset.txt"), b"\x00\xff").unwrap();
    let mut pins = Vec::new();
    for n in 1..=2 {
        fs::write(
            dir.join("modules/widget/main.tf"),
            format!("output \"version\" {{ value = {n} }}\n"),
        )
        .unwrap();
        run(dir, &["add", "modules"]);
        run(dir, &["commit", "-qm", "module"]);
        pins.push(json!({
            "tag": format!("widget/v{n}"), "subdirectory": "modules/widget",
            "commit": run(dir, &["rev-parse", "HEAD"]),
        }));
    }
    // The operator's mapping is authoritative, never a live tag lookup.
    run(dir, &["tag", "widget/v1", "HEAD"]);
    run(dir, &["clone", "-q", "--bare", ".", "example/widgets.git"]);
    let bindings = json!([{
        "project_id": Uuid::nil(), "environment": "test", "repository": "example/widgets", "pins": pins,
    }]);
    (root, bindings)
}

pub(super) fn registry(root: &TempDir, bindings: &mut Value) {
    let dir = bundle(root).join("network");
    fs::create_dir(&dir).unwrap();
    run(&dir, &["init", "--quiet", "--template="]);
    fs::write(dir.join("main.tf"), "output \"network\" { value = 42 }\n").unwrap();
    run(&dir, &["add", "main.tf"]);
    run(&dir, &["commit", "-qm", "registry module"]);
    run(
        &dir,
        &["clone", "-q", "--bare", ".", "../example/network.git"],
    );
    bindings.as_array_mut().unwrap().push(json!({
        "project_id": Uuid::nil(), "environment": "test", "repository": "example/network",
        "pins": [{ "source": "example/network/aws", "version": "2.0.0", "subdirectory": ".",
            "commit": run(&dir, &["rev-parse", "HEAD"]) }],
    }));
}

pub(super) fn write_bindings(catalog: &TempDir, bindings: &Value) {
    fs::write(bundle(catalog).join("bindings.json"), bindings.to_string()).unwrap();
}

pub(super) fn stage(catalog: &TempDir, bindings: &Value, job: &TempDir) -> anyhow::Result<String> {
    write_bindings(catalog, bindings);
    stage_normal_modules(catalog.path(), job.path(), DESTINATION, Uuid::nil(), "test")
}

pub(super) fn job(source: &str) -> TempDir {
    let job = tempfile::tempdir().unwrap();
    fs::write(
        job.path().join("main.tf"),
        format!("module \"one\" {{ source = \"{source}\" }}\n"),
    )
    .unwrap();
    job
}

#[cfg(unix)]
pub(super) fn symlink_commit(root: &TempDir) -> String {
    let dir = bundle(root);
    let dir = dir.as_path();
    std::os::unix::fs::symlink("../unapproved", dir.join("modules/widget/link")).unwrap();
    run(dir, &["add", "modules"]);
    run(dir, &["commit", "-qm", "link"]);
    fs::rename(dir.join("example/widgets.git"), dir.join("old.git")).unwrap();
    run(dir, &["clone", "-q", "--bare", ".", "example/widgets.git"]);
    run(dir, &["rev-parse", "HEAD"])
}

pub(super) fn tree_oid(root: &TempDir) -> String {
    run(&bundle(root), &["rev-parse", "HEAD^{tree}"])
}
