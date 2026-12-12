//! The domain may use mire, but it must not talk to the outside itself, and it must not read the
//! clock. Two checks: the direct dependency list Cargo resolves, and the source, because CI has no
//! clippy step yet (clippy.toml carries the same list for local builds).
//!
//! Only direct dependencies are checked: mire brings sqlx in transitively, and that is allowed. The
//! source scan reads code lines only, so a doc comment may name `Utc::now` while explaining why the
//! domain does not call it.

use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

use serde_json::Value;

const IO_CRATES: [&str; 7] = [
    "sqlx",
    "tokio",
    "reqwest",
    "tonic",
    "hyper",
    "async-nats",
    "uintegrationevent",
];

const CLOCK_CALLS: [&str; 4] = ["Utc::now", "Local::now", "SystemTime::now", "Instant::now"];

fn is_io(name: &str) -> bool {
    IO_CRATES.contains(&name) || name.starts_with("aws-")
}

/// Cargo's own view, so workspace inheritance, renames and target-specific tables are all resolved
/// to the real package name.
fn shipped_dependencies() -> Vec<String> {
    let output = Command::new(env!("CARGO"))
        .args(["metadata", "--locked", "--no-deps", "--format-version", "1"])
        .args([
            "--manifest-path",
            concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml"),
        ])
        .output()
        .expect("run cargo metadata");
    assert!(output.status.success(), "cargo metadata failed");
    let metadata: Value = serde_json::from_slice(&output.stdout).unwrap();
    let domain = metadata["packages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|package| package["name"] == "forest-domain")
        .expect("forest-domain in cargo metadata");
    domain["dependencies"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|dependency| dependency["kind"] != "dev")
        .map(|dependency| dependency["name"].as_str().unwrap().to_string())
        .collect()
}

fn rust_sources(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut walk = vec![dir.to_path_buf()];
    while let Some(path) = walk.pop() {
        for entry in fs::read_dir(&path).unwrap_or_else(|err| panic!("{}: {err}", path.display())) {
            let entry = entry.unwrap().path();
            if entry.is_dir() {
                walk.push(entry);
            } else if entry.extension().is_some_and(|ext| ext == "rs") {
                found.push(entry);
            }
        }
    }
    found.sort();
    found
}

#[test]
fn the_domain_depends_on_no_io_crate_directly() {
    let shipped = shipped_dependencies();
    let io: Vec<&String> = shipped.iter().filter(|name| is_io(name)).collect();

    assert!(io.is_empty(), "forest-domain depends on I/O crates: {io:?}");
}

/// A file's lines without comments: `//`, `///` and `//!` lines document the rule rather than break
/// it.
fn code_only(source: &str) -> String {
    source
        .lines()
        .filter(|line| !line.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn the_domain_source_reads_no_clock() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut sites = Vec::new();
    for file in rust_sources(&src) {
        let source = fs::read_to_string(&file).unwrap();
        let code = code_only(&source);
        for call in CLOCK_CALLS {
            if code.contains(call) {
                sites.push(format!("{}: {call}", file.display()));
            }
        }
    }
    assert!(
        sites.is_empty(),
        "the domain takes the time as a value; pass it in the command instead:\n{}",
        sites.join("\n")
    );
}

#[test]
fn an_io_crate_is_recognised_by_name_or_by_aws_prefix() {
    assert!(is_io("sqlx"));
    assert!(is_io("aws-sdk-ecs"));
    assert!(!is_io("mire"));
    assert!(!is_io("serde"));
}
