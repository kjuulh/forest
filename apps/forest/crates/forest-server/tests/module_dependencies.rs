//! The layered layout, enforced: `docs/architecture/layout.md`.
//!
//! Four kinds of check live here.
//!
//! * `workspace_crates_only_depend_inward` reads Cargo's own view of the workspace and refuses an
//!   edge the layer order does not allow. Every crate has a policy, and a crate with none fails.
//! * `features_are_only_commands_queries_and_sagas` pins the feature folder set.
//! * `new_code_goes_into_a_layer_crate` is the ratchet, and it names files, not modules: every `.rs`
//!   file under `forest-server/src` must be one of the composition files or a row of
//!   `left_to_move.allow`.
//! * Five source scans (`tonic_stays_in_its_layer`, `generated_grpc_types_stay_at_the_edge`,
//!   `sql_stays_in_persistence`, `transactions_stay_in_the_write_path`,
//!   `mire_event_tables_are_never_queried_directly`) find the sites that must move into a layer
//!   crate. Each carries an exception list beside this file.
//!
//! The lists are `tests/module_dependencies/*.allow`: one site per line, `#` for comments, paths
//! relative to `apps/forest/crates`. "May only shrink" holds through the stale-row check and review,
//! not through a frozen copy: a row whose site is gone fails whoever removed the code, so a row only
//! ever outlives code that is still there, and a new row is a one-line diff in a file whose whole
//! purpose is that list.
//!
//! Test code is out of scope: the accept tests inspect the event store on purpose.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::LazyLock,
};

/// `apps/forest/crates`.
fn crates_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crates/forest-server has a parent")
        .to_path_buf()
}

/// The files forest-server keeps when the layout is done: the two entry points, the state, the CLI
/// and the gRPC mount. Everything else under `src` is code that belongs in a layer crate.
const COMPOSITION: &[&str] = &[
    "forest-server/src/cli.rs",
    "forest-server/src/grpc.rs",
    "forest-server/src/lib.rs",
    "forest-server/src/main.rs",
    "forest-server/src/state.rs",
];

/// Directories under `src` whose files are composition too: `cli/` is the admin CLI, which stays in
/// the server and talks to the API like any other client, and `state/` holds the `<Type>State`
/// traits that build a feature group out of `State`.
const COMPOSITION_DIRS: &[&str] = &["forest-server/src/cli/", "forest-server/src/state/"];

fn is_composition(path: &str) -> bool {
    COMPOSITION.contains(&path) || COMPOSITION_DIRS.iter().any(|dir| path.starts_with(dir))
}

/// forest-server plus the layer crates: what the source scans look at. The CLI, the runner and the
/// SDK are gRPC clients and keep their tonic; they are not part of this layout.
const LAYER_CRATES: &[&str] = &[
    "forest-server",
    "forest-domain",
    "forest-pipeline",
    "forest-persistence",
    "forest-infrastructure",
    "forest-grpc-mapping",
    "forest-features",
];

/// What a scan looks for, as text. Scans read code lines only (see `code_only`); the sites they
/// cannot see are listed in `docs/architecture/layout.md`.
const TONIC_NEEDLES: &[&str] = &["tonic::", "tonic_health", "use tonic"];
const GRPC_TYPE_NEEDLES: &[&str] = &["forest_grpc_interface"];
const SQL_NEEDLES: &[&str] = &["sqlx::query", "raw_sql", "QueryBuilder"];
const TRANSACTION_NEEDLES: &[&str] = &["TransactionScope", "begin_transaction", ".begin()"];
const MIRE_TABLE_NEEDLES: &[&str] = &["es_events", "es_streams", "es_subscriptions"];

/// The edge of forest-server: the composition, the delegating `grpc/` service impls, the binaries
/// and the wiring. The rest of `forest-server/src` is code on its way into a layer crate.
fn server_edge(path: &str) -> bool {
    const EDGE: &[&str] = &[
        "forest-server/src/bin/",
        "forest-server/src/config/",
        "forest-server/src/grpc/",
        "forest-server/src/wiring/",
    ];
    is_composition(path) || EDGE.iter().any(|prefix| path.starts_with(prefix))
}

/// Where the generated proto types belong: the server's edge, the conversion crate, and a feature's
/// transport entry. Nowhere else in a layer crate, because an alias re-export would hide every use.
fn may_speak_grpc(path: &str) -> bool {
    server_edge(path) || path.starts_with("forest-grpc-mapping/") || feature_entry(path)
}

/// A feature's transport entry, `commands/<verb_noun>/grpc.rs` and its query and saga twins.
fn feature_entry(path: &str) -> bool {
    path.starts_with("forest-features/") && path.ends_with("/grpc.rs")
}

/// The infrastructure may use tonic for its auth layer and telemetry, but never the generated types:
/// it must not know the wire. The domain, the pipeline, the persistence and the features keep their
/// distance from both.
fn may_use_tonic(path: &str) -> bool {
    may_speak_grpc(path) || path.starts_with("forest-infrastructure/")
}

/// SQL belongs to `forest-persistence`.
fn owns_sql(path: &str) -> bool {
    path.starts_with("forest-persistence/")
}

/// One write path: `forest-pipeline` opens the transaction, `forest-persistence` runs the SQL in it.
fn owns_transactions(path: &str) -> bool {
    path.starts_with("forest-pipeline/") || path.starts_with("forest-persistence/")
}

/// Every `.rs` file under `dir`, as paths relative to `apps/forest/crates`.
fn files_below(dir: &Path) -> BTreeSet<String> {
    let root = crates_dir();
    let mut found = BTreeSet::new();
    let mut walk = vec![dir.to_path_buf()];
    while let Some(path) = walk.pop() {
        let entries = fs::read_dir(&path).unwrap_or_else(|err| panic!("{}: {err}", path.display()));
        for entry in entries {
            let entry = entry.unwrap().path();
            if entry.is_dir() {
                walk.push(entry);
            } else if entry.extension().is_some_and(|ext| ext == "rs") {
                found.insert(
                    entry
                        .strip_prefix(&root)
                        .expect("scanned file is under crates/")
                        .to_string_lossy()
                        .into_owned(),
                );
            }
        }
    }
    found
}

/// The code of every layer-crate file, read once: a scan matches code, so a doc comment that names a
/// type or a statement is not a site. Without that, documenting a rule would break it.
fn layer_sources() -> &'static BTreeMap<String, String> {
    static SOURCES: LazyLock<BTreeMap<String, String>> = LazyLock::new(|| {
        let root = crates_dir();
        let mut sources = BTreeMap::new();
        for crate_name in LAYER_CRATES {
            for path in files_below(&root.join(crate_name).join("src")) {
                let file = root.join(&path);
                let source = fs::read_to_string(&file)
                    .unwrap_or_else(|err| panic!("{}: {err}", file.display()));
                sources.insert(path, code_only(&source));
            }
        }
        sources
    });
    &SOURCES
}

/// A file's lines without comments: `//`, `///` and `//!` lines document the rule rather than use
/// what they name.
fn code_only(source: &str) -> String {
    source
        .lines()
        .filter(|line| !line.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The layer-crate files that mention one of `needles` in code.
fn sites(needles: &[&str]) -> BTreeSet<String> {
    layer_sources()
        .iter()
        .filter(|(_, source)| needles.iter().any(|needle| source.contains(needle)))
        .map(|(path, _)| path.clone())
        .collect()
}

/// One exception list, `tests/module_dependencies/<name>.allow`: `#` comments and blank lines are
/// ignored, one site per line.
fn allow(name: &str) -> Vec<String> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/module_dependencies")
        .join(format!("{name}.allow"));
    let source =
        fs::read_to_string(&path).unwrap_or_else(|err| panic!("{}: {err}", path.display()));
    source
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(str::to_owned)
        .collect()
}

/// A shrink-only exception list. `exceptions` must cover every site outside `allowed`, every row
/// must still be a site, and a row is never the answer for something new: the answer is `hint`.
fn ratchet(
    rule: &str,
    sites: &BTreeSet<String>,
    allowed: impl Fn(&str) -> bool,
    exceptions: &[String],
    hint: &str,
) -> Vec<String> {
    let list: BTreeSet<&str> = exceptions.iter().map(String::as_str).collect();
    assert_eq!(
        list.len(),
        exceptions.len(),
        "{rule}: duplicate row in the exception list"
    );
    let mut failures = Vec::new();
    for site in sites {
        if !allowed(site) && !list.contains(site.as_str()) {
            failures.push(format!(
                "{rule}: {site} holds something that belongs elsewhere - {hint} \
                 (docs/architecture/layout.md)"
            ));
        }
    }
    for entry in &list {
        if !sites.contains(*entry) {
            failures.push(format!(
                "{rule}: obsolete row, its site is gone: {entry}; delete the row"
            ));
        }
    }
    failures
}

/// The ratchet helper is what every scan leans on, so it gets its own test: a stale row and an
/// unlisted site both fail, and a shrinking list passes.
#[test]
fn a_ratchet_can_shrink_but_cannot_gain_sites() {
    let seeded: Vec<String> = ["a.rs", "b.rs"].map(String::from).to_vec();
    let one = || vec!["a.rs".to_string()];
    let none = |_: &str| false;
    let sites = BTreeSet::from(["a.rs".to_string(), "b.rs".to_string()]);

    // The scaffold's own state passes.
    assert!(ratchet("rule", &sites, none, &seeded, "hint").is_empty());

    // The shrink that is wanted: the site leaves the scan, so its row leaves the list.
    let shrunk = BTreeSet::from(["a.rs".to_string()]);
    assert!(ratchet("rule", &shrunk, none, &one(), "hint").is_empty());

    // A row whose site is gone is stale: the list may not keep it.
    assert_eq!(
        ratchet("rule", &shrunk, none, &seeded, "hint"),
        ["rule: obsolete row, its site is gone: b.rs; delete the row"]
    );

    // Dropping a row while its site is still there turns the site into a failure, and the message
    // points at the layer crate rather than at the list.
    assert_eq!(
        ratchet("rule", &sites, none, &one(), "hint"),
        ["rule: b.rs holds something that belongs elsewhere - hint (docs/architecture/layout.md)"]
    );

    // A site the rule's own layer covers needs no row.
    let layer = |path: &str| path == "b.rs";
    assert!(ratchet("rule", &sites, layer, &one(), "hint").is_empty());
}

#[test]
fn workspace_crates_only_depend_inward() {
    let output = Command::new(env!("CARGO"))
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .args(["metadata", "--locked", "--no-deps", "--format-version", "1"])
        .output()
        .expect("run cargo metadata");
    assert!(output.status.success(), "cargo metadata failed");
    let metadata: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let packages = metadata["packages"].as_array().unwrap();
    let members: BTreeSet<_> = packages
        .iter()
        .map(|package| package["name"].as_str().unwrap())
        .collect();
    let mut forbidden = Vec::new();
    for package in packages {
        let name = package["name"].as_str().unwrap();
        let allowed = allowed_crate_dependencies(name);
        for dependency in package["dependencies"].as_array().unwrap() {
            let target = dependency["name"].as_str().unwrap();
            // The codec boundary applies to test targets too.
            if dependency["kind"] == "dev" && target != "forest-state-envelope" {
                continue;
            }
            if members.contains(target) && !allowed.contains(&target) {
                forbidden.push(format!("{name} -> {target}"));
            }
        }
    }
    assert!(
        forbidden.is_empty(),
        "forbidden crate dependencies, see docs/architecture/layout.md: {}",
        forbidden.join(", ")
    );
}

/// Every crate of the workspace, and the crates it may point at. The edges of the layer crates are
/// the ones `docs/architecture/layout.md` records; the others are what the workspace has today, and
/// they may only change deliberately. A crate missing from the table fails the test.
fn allowed_crate_dependencies(name: &str) -> &'static [&'static str] {
    match name {
        "build-docker" => &["forest-build-core"],
        "build-go" => &["forest-build-core"],
        "build-rust" => &["forest-build-core"],
        "build-rust-example" => &["forest-sdk"],
        "checkout" => &["forest-sdk"],
        "ecs-service" => &["forest-sdk"],
        "forest" => &[
            "forest-grpc-interface",
            "forest-manifest",
            "forest-models",
            "forest-policy",
            "forest-release-intents-proto",
            "forest-sdk",
            "forest-sdk-codegen",
        ],
        "forest-build-core" => &["forest-sdk"],
        "forest-domain" => &["forest-manifest", "forest-policy"],
        "forest-ecs-task" => &["forest-lifecycle"],
        "forest-features" => &[
            "forest-domain",
            "forest-grpc-interface",
            "forest-grpc-mapping",
            "forest-hubspot-pr-source",
            "forest-infrastructure",
            "forest-persistence",
            "forest-pipeline",
            "forest-plan-summary",
            "forest-release-intents-proto",
        ],
        "forest-hubspot-pr-source" => &[],
        "forest-grpc-interface" => &[],
        "forest-grpc-mapping" => &[
            "forest-domain",
            "forest-grpc-interface",
            "forest-persistence",
            "forest-release-intents-proto",
        ],
        "forest-hello" => &[],
        "forest-infrastructure" => &[
            "forest-domain",
            "forest-hubspot-pr-source",
            "forest-pipeline",
            "forest-plan-summary",
            "forest-state-envelope",
        ],
        "forest-lifecycle" => &[],
        "forest-manifest" => &[],
        "forest-models" => &["forest-grpc-interface"],
        "forest-persistence" => &["forest-domain", "forest-pipeline"],
        "forest-pipeline" => &["forest-domain"],
        "forest-plan-summary" => &[],
        "forest-policy" => &[],
        "forest-release-intents-proto" => &[],
        "forest-runner" => &["forest-grpc-interface"],
        "forest-sdk" => &[],
        "forest-sdk-codegen" => &[],
        "forest-server" => &[
            "forest-domain",
            "forest-ecs-task",
            "forest-features",
            "forest-grpc-interface",
            "forest-grpc-mapping",
            "forest-infrastructure",
            "forest-lifecycle",
            "forest-manifest",
            "forest-models",
            "forest-persistence",
            "forest-pipeline",
            "forest-policy",
            "forest-release-intents-proto",
            "forest-runner",
            "forest-state-envelope",
        ],
        "forest-state-envelope" => &[],
        "git-commit-push" => &["forest-sdk"],
        "git-init" => &["forest-sdk"],
        "gitea-create-repo" => &["forest-sdk"],
        "init" => &["forest-sdk"],
        "kubernetes-service" => &["forest-sdk"],
        "render-template" => &["forest-sdk"],
        "rust-podinfo" => &[],
        "service-example" => &[],
        "terraform-service" => &["forest-sdk"],
        _ => panic!("crate has no dependency policy: {name}"),
    }
}

#[test]
fn features_are_only_commands_queries_and_sagas() {
    let src = crates_dir().join("forest-features/src");
    let names = |dir: &Path| -> BTreeSet<String> {
        fs::read_dir(dir)
            .unwrap_or_else(|err| panic!("{}: {err}", dir.display()))
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect()
    };
    let top: BTreeSet<String> = ["commands", "lib.rs", "queries", "sagas"]
        .map(String::from)
        .into();
    assert_eq!(
        names(&src),
        top,
        "forest-features/src holds only the three kinds"
    );
    for kind in ["commands", "queries", "sagas"] {
        let dir = src.join(kind);
        let loose: Vec<_> = names(&dir)
            .into_iter()
            .filter(|name| name != "mod.rs" && !dir.join(name).is_dir())
            .collect();
        assert!(
            loose.is_empty(),
            "{kind}/ holds files, not feature folders: {loose:?}"
        );
    }
}

/// The layout is a place, not a promise: a new `.rs` file under `forest-server/src` is new code in
/// the wrong crate, and the fix is a layer crate rather than a row here.
#[test]
fn new_code_goes_into_a_layer_crate() {
    let present = files_below(&Path::new(env!("CARGO_MANIFEST_DIR")).join("src"));
    let rows = allow("left_to_move");
    let listed: BTreeSet<String> = rows.iter().cloned().collect();
    assert_eq!(
        listed.len(),
        rows.len(),
        "left_to_move.allow has a duplicate row"
    );
    let mut failures = Vec::new();
    for file in &present {
        if !is_composition(file) && !listed.contains(file) {
            failures.push(format!(
                "{file}: new code in forest-server - put new code in a layer crate \
                 (docs/architecture/layout.md)"
            ));
        }
    }
    for entry in &listed {
        if !present.contains(entry) {
            failures.push(format!(
                "{entry}: obsolete row, the file is gone; delete the row from \
                 tests/module_dependencies/left_to_move.allow"
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn tonic_stays_in_its_layer() {
    let found = sites(TONIC_NEEDLES);
    let failures = ratchet(
        "tonic",
        &found,
        may_use_tonic,
        &allow("tonic_sites"),
        "use tonic in forest-infrastructure, forest-grpc-mapping, the server's edge or a feature's \
         grpc.rs",
    );
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// The generated proto types are the wire, so they stay at the edge: the server's impls, the
/// conversion crate, or a feature's transport entry. An alias re-export would hide every later use
/// from this scan, which is why no layer crate may hold one.
#[test]
fn generated_grpc_types_stay_at_the_edge() {
    let found = sites(GRPC_TYPE_NEEDLES);
    let failures = ratchet(
        "generated proto types",
        &found,
        may_speak_grpc,
        &allow("grpc_interface_sites"),
        "convert at the edge: forest-grpc-mapping or the feature's grpc.rs",
    );
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn sql_stays_in_persistence() {
    let found = sites(SQL_NEEDLES);
    let failures = ratchet(
        "SQL",
        &found,
        owns_sql,
        &allow("sql_sites"),
        "move the statement into forest-persistence",
    );
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn transactions_stay_in_the_write_path() {
    let found = sites(TRANSACTION_NEEDLES);
    let failures = ratchet(
        "transactions",
        &found,
        owns_transactions,
        &allow("transaction_sites"),
        "write through forest-pipeline, or run the SQL inside its transaction",
    );
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// mire owns the `es_*` tables, and the redesign may partition them, so no forest code may read or
/// write them directly. The one exception is the migration tool that backfills them.
#[test]
fn mire_event_tables_are_never_queried_directly() {
    let found = sites(MIRE_TABLE_NEEDLES);
    let failures = ratchet(
        "mire tables",
        &found,
        |_| false,
        &allow("es_sql_sites"),
        "go through mire rather than its tables",
    );
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
