use super::*;

const SHA: &str = "1123456789abcdef0123456789abcdef01234567";

fn tree(extra: &[(&str, &str, &str)]) -> Tree {
    Tree {
        sha: SHA.into(),
        truncated: false,
        tree: [
            ("main.tf", "blob", "100644"),
            (LOCK, "blob", "100644"),
            ("asset.zip", "blob", "100644"),
            ("excluded/other.tf", "blob", "100644"),
            ("scripts/run.sh", "blob", "100755"),
            ("module/local.tftpl", "blob", "100644"),
            ("policies/role.json", "blob", "100644"),
            ("assets/example.png", "blob", "100644"),
            ("private.tfvars", "blob", "100644"),
        ]
        .into_iter()
        .chain(extra.iter().copied())
        .map(|(path, kind, mode)| TreeEntry {
            path: path.into(),
            kind: kind.into(),
            mode: mode.into(),
            sha: SHA.into(),
        })
        .collect(),
    }
}

#[test]
fn packages_the_complete_safe_tracked_root_without_includes() {
    let files = select_files(tree(&[]), parse_sha(SHA).unwrap(), Some("excluded")).unwrap();
    assert_eq!(
        files.keys().map(String::as_str).collect::<Vec<_>>(),
        [
            LOCK,
            "asset.zip",
            "assets/example.png",
            "main.tf",
            "module/local.tftpl",
            "policies/role.json",
            "scripts/run.sh"
        ]
    );
}

#[test]
fn tracked_text_can_exceed_the_binary_asset_limit() {
    let oid = parse_sha(SHA).unwrap();
    let size = native_asset::MAX_BINARY_BYTES + 1;
    let blob = |bytes: Vec<u8>| Blob {
        sha: SHA.into(),
        size: bytes.len(),
        encoding: "base64".into(),
        content: STANDARD.encode(bytes),
    };

    let text = "a".repeat(size);
    let bytes = decode_source_blob(blob(text.as_bytes().to_vec()), oid, "asset.txt").unwrap();
    assert_eq!(
        native_asset::encode_source("asset.txt", bytes).unwrap(),
        text
    );

    let opaque = decode_source_blob(blob(vec![0xff; size]), oid, "asset.bin").unwrap();
    assert!(native_asset::encode_source("asset.bin", opaque).is_err());
    assert!(decode_source_blob(blob(vec![0; size]), oid, "asset.zip").is_err());
}

#[test]
fn an_incomplete_or_substituted_source_is_never_packaged() {
    let id = parse_sha(SHA).unwrap();
    for offending in [
        ("forest/config.json", "blob", "100644"),
        ("link.tf", "blob", "120000"),
        ("module.tf", "commit", "160000"),
        ("MAIN.tf", "blob", "100644"),
        ("../escape.tf", "blob", "100644"),
        ("secrets.tfvars.tf", "blob", "100644"),
    ] {
        assert!(select_files(tree(&[offending]), id, None).is_err());
    }
    let mut incomplete = tree(&[]);
    incomplete.truncated = true;
    assert!(select_files(incomplete, id, None).is_err());
    let mut without_lock = tree(&[]);
    without_lock.tree.retain(|entry| entry.path != LOCK);
    assert!(select_files(without_lock, id, None).is_err());
}

#[test]
fn protected_branch_and_merge_parent_checks_refuse_stale_revisions() {
    let live = parse_sha(SHA).unwrap();
    let head = parse_sha("a123456789abcdef0123456789abcdef01234567").unwrap();
    let commit = Commit {
        sha: SHA.into(),
        tree: ObjectId { sha: SHA.into() },
        parents: [head, live]
            .into_iter()
            .map(|sha| ObjectId {
                sha: sha.as_str().into(),
            })
            .collect(),
    };
    assert!(!commit.has_parents(live, head).unwrap());
    assert!(commit.has_parents(head, live).unwrap());
    for (name, protected) in [("main", false), ("other", true)] {
        let branch = Branch {
            name: name.into(),
            protected,
            commit: ObjectId { sha: SHA.into() },
        };
        assert!(branch.protected_tip("main").unwrap().is_none());
    }
    let branch = Branch {
        name: "main".into(),
        protected: true,
        commit: ObjectId { sha: SHA.into() },
    };
    assert!(
        branch
            .protected_tip("main")
            .unwrap()
            .is_some_and(|sha| sha == live)
    );
}

#[test]
fn only_github_confirms_that_a_pull_request_merged_into_the_source_branch() {
    let head = parse_sha(SHA).unwrap();
    let merge = parse_sha(&"e".repeat(40)).unwrap();
    let pull = |state: &str, merged: Option<bool>| -> PullRequest {
        serde_json::from_value(serde_json::json!({
            "number": 712, "state": state, "merged": merged, "merge_commit_sha": "e".repeat(40),
            "head": {"sha": SHA, "ref": "feature", "repo": {"id": 87}},
            "base": {"sha": "c".repeat(40), "ref": "main", "repo": {"id": 87}}
        }))
        .unwrap()
    };
    assert_eq!(
        pull("open", None).state_on(87, Some("main")).unwrap(),
        PullState::Open { head }
    );
    assert_eq!(
        pull("closed", Some(true))
            .state_on(87, Some("main"))
            .unwrap(),
        PullState::Merged { head, merge }
    );
    for merged in [Some(false), None] {
        assert_eq!(
            pull("closed", merged).state_on(87, Some("main")).unwrap(),
            PullState::Other
        );
    }
    assert_eq!(
        pull("closed", Some(true))
            .state_on(87, Some("release"))
            .unwrap(),
        PullState::Other
    );
    let mut fork = pull("open", None);
    fork.head.repo = None;
    assert_eq!(fork.state_on(87, Some("main")).unwrap(), PullState::Other);
    assert!(pull("open", None).state_on(88, Some("main")).is_err());
    assert!(pull("draft", None).state_on(87, Some("main")).is_err());
    let mut unknown = pull("closed", Some(true));
    unknown.merge_commit_sha = None;
    assert!(unknown.state_on(87, Some("main")).is_err());
}
