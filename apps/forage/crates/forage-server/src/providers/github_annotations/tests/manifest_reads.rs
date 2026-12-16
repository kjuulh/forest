use base64::{Engine, engine::general_purpose::STANDARD};

use super::*;
use crate::providers::github_annotations::pr_inputs::{ManifestRead, ManifestUnavailable};

const BASE: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const MERGE: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const BASE_TREE: &str = "cccccccccccccccccccccccccccccccccccccccc";
const MERGE_TREE: &str = "dddddddddddddddddddddddddddddddddddddddd";
const BASE_BLOB: &str = "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee";
const MERGE_BLOB: &str = "ffffffffffffffffffffffffffffffffffffffff";

fn pull() -> Value {
    json!({
        "number":42,"state":"open","mergeable":true,"merge_commit_sha":MERGE,
        "base":{"ref":"main","sha":BASE,"repo":{"id":93}},
        "head":{"ref":"fixture","sha":SHA,"repo":{"id":93}},
        "url":"https://untrusted.invalid/never-sent"
    })
}

fn get(suffix: &str, body: Value) -> Step {
    Step::json(
        Method::GET,
        format!("/repos/acme/demo/{suffix}"),
        StatusCode::OK,
        body,
    )
    .bearer(if suffix.starts_with("git/") {
        CONTENTS_TOKEN
    } else {
        PR_READ_TOKEN
    })
}

fn commit(sha: &str, tree: &str, parents: &[&str]) -> Step {
    let parents: Vec<_> = parents.iter().map(|sha| json!({"sha":sha})).collect();
    get(
        &format!("git/commits/{sha}"),
        json!({"sha":sha,"tree":{"sha":tree},"parents":parents}),
    )
}

fn entry(blob: &str) -> Value {
    json!({"path":"forest.cue","sha":blob,"type":"blob","mode":"100644"})
}

fn tree(sha: &str, entries: Vec<Value>) -> Step {
    get(
        &format!("git/trees/{sha}"),
        json!({"sha":sha,"truncated":false,"tree":entries}),
    )
}

fn blob(sha: &str, bytes: &[u8]) -> Step {
    get(
        &format!("git/blobs/{sha}"),
        json!({"sha":sha,"encoding":"base64","size":bytes.len(),"content":format!("{}\n",STANDARD.encode(bytes))}),
    )
}

fn selection() -> Vec<Step> {
    vec![
        mint_scoped("pull_requests", "read"),
        get("pulls/42", pull()),
        mint_scoped("contents", "read"),
        commit(MERGE, MERGE_TREE, &[BASE, SHA]),
        commit(BASE, BASE_TREE, &[]),
    ]
}

#[tokio::test]
async fn reads_only_the_pinned_base_and_verified_candidate_merge_objects() {
    let fake = FakeGitHub::start(|_| {
        let mut steps = selection();
        steps.extend([
            tree(BASE_TREE, vec![entry(BASE_BLOB)]),
            tree(MERGE_TREE, vec![entry(MERGE_BLOB)]),
            blob(BASE_BLOB, b"project: metadata: tags: [\"before\"]"),
            blob(MERGE_BLOB, b"project: metadata: tags: [\"after\"]"),
        ]);
        steps
    })
    .await;
    let ManifestRead::Ready(result) = fake.app.read_pr_manifests(&target()).await.unwrap() else {
        panic!("expected pinned manifests")
    };
    assert_eq!(result.target_branch(), "main");
    assert_eq!(result.base().as_str(), BASE);
    assert_eq!(result.head().as_str(), SHA);
    assert_eq!(result.candidate().as_str(), MERGE);
    assert_eq!(
        result.base_manifest(),
        Some("project: metadata: tags: [\"before\"]")
    );
    assert_eq!(
        result.candidate_manifest(),
        Some("project: metadata: tags: [\"after\"]")
    );
    fake.finished();
}

#[tokio::test]
async fn foreign_or_pending_or_stale_heads_never_mint_a_contents_token() {
    for (field, value, reason) in [
        (
            "/head/repo",
            json!({"id":94}),
            ManifestUnavailable::UntrustedHead,
        ),
        (
            "/head/repo",
            Value::Null,
            ManifestUnavailable::UntrustedHead,
        ),
        ("/head/sha", json!(BASE), ManifestUnavailable::Stale),
        ("/state", json!("closed"), ManifestUnavailable::Closed),
        (
            "/mergeable",
            json!(false),
            ManifestUnavailable::MergeConflict,
        ),
        ("/mergeable", Value::Null, ManifestUnavailable::MergePending),
    ] {
        let fake = FakeGitHub::start(|_| {
            let mut pr = pull();
            *pr.pointer_mut(field).unwrap() = value;
            vec![mint_scoped("pull_requests", "read"), get("pulls/42", pr)]
        })
        .await;
        assert!(
            matches!(fake.app.read_pr_manifests(&target()).await, Ok(ManifestRead::Unavailable(actual)) if actual == reason)
        );
        fake.finished();
    }
}

#[tokio::test]
async fn a_cached_merge_with_wrong_parents_never_reads_a_tree() {
    for parents in [[BASE, BASE_BLOB], [SHA, BASE]] {
        let fake = FakeGitHub::start(|_| {
            vec![
                mint_scoped("pull_requests", "read"),
                get("pulls/42", pull()),
                mint_scoped("contents", "read"),
                commit(MERGE, MERGE_TREE, &parents),
            ]
        })
        .await;
        assert!(matches!(
            fake.app.read_pr_manifests(&target()).await,
            Ok(ManifestRead::Unavailable(ManifestUnavailable::Stale))
        ));
        fake.finished();
    }
}

#[tokio::test]
async fn a_commit_echo_from_another_sha_is_not_used_to_read_any_tree() {
    let fake = FakeGitHub::start(|_| {
        vec![
            mint_scoped("pull_requests", "read"),
            get("pulls/42", pull()),
            mint_scoped("contents", "read"),
            get(
                &format!("git/commits/{MERGE}"),
                json!({"sha":SHA,"tree":{"sha":MERGE_TREE},"parents":[{"sha":BASE},{"sha":SHA}]}),
            ),
        ]
    })
    .await;
    assert!(matches!(
        fake.app.read_pr_manifests(&target()).await,
        Err(GitHubAnnotationError::InvalidResponse)
    ));
    fake.finished();
}

#[tokio::test]
async fn oversized_installation_token_response_cannot_authorize_reads() {
    let fake = FakeGitHub::start(|_| {
        let mut step = mint_scoped("pull_requests", "read");
        step.response = (
            StatusCode::CREATED,
            axum::Json(json!({
                "token": PR_READ_TOKEN,
                "expires_at": "2099-01-01T00:00:00Z",
                "permissions": {"pull_requests": "read"},
                "repositories": [{"id": 93, "full_name": "Acme/Demo"}],
                "unused": "x".repeat(64 * 1024),
            })),
        )
            .into_response();
        vec![step]
    })
    .await;
    assert!(matches!(
        fake.app.read_pr_manifests(&target()).await,
        Err(GitHubAnnotationError::InvalidResponse)
    ));
    fake.finished();
}

#[tokio::test]
async fn identical_blob_is_read_once_and_proven_absence_remains_distinct() {
    for include_base in [true, false] {
        let fake = FakeGitHub::start(|_| {
            let mut steps = selection();
            steps.extend([
                tree(
                    BASE_TREE,
                    include_base
                        .then(|| entry(MERGE_BLOB))
                        .into_iter()
                        .collect(),
                ),
                tree(MERGE_TREE, vec![entry(MERGE_BLOB)]),
                blob(MERGE_BLOB, b"manifest"),
            ]);
            steps
        })
        .await;
        let ManifestRead::Ready(result) = fake.app.read_pr_manifests(&target()).await.unwrap()
        else {
            panic!("expected pinned manifests")
        };
        assert_eq!(result.base_manifest(), include_base.then_some("manifest"));
        assert_eq!(result.candidate_manifest(), Some("manifest"));
        fake.finished();
    }
}

#[tokio::test]
async fn truncated_symlink_and_duplicate_trees_fail_closed() {
    for body in [
        json!({"sha":BASE_TREE,"truncated":true,"tree":[]}),
        json!({"sha":MERGE_TREE,"truncated":false,"tree":[]}),
        json!({"sha":BASE_TREE,"truncated":false,"tree":[{"path":"forest.cue","mode":"120000","type":"blob","sha":BASE_BLOB}]}),
        json!({"sha":BASE_TREE,"truncated":false,"tree":[entry(BASE_BLOB),entry(MERGE_BLOB)]}),
    ] {
        let fake = FakeGitHub::start(|_| {
            let mut steps = selection();
            steps.push(get(&format!("git/trees/{BASE_TREE}"), body));
            steps
        })
        .await;
        assert!(matches!(
            fake.app.read_pr_manifests(&target()).await,
            Err(GitHubAnnotationError::InvalidResponse)
        ));
        fake.finished();
    }
}

#[tokio::test]
async fn invalid_blob_bytes_and_excessive_response_are_not_exposed() {
    for body in [
        json!({"sha":BASE_BLOB,"encoding":"base64","size":1,"content":"/w=="}),
        json!({"sha":MERGE_BLOB,"encoding":"base64","size":1,"content":"eA=="}),
        json!({"sha":BASE_BLOB,"encoding":"base64","size":0,"content":"sensitive-form"}),
        json!({"sha":BASE_BLOB,"encoding":"base64","size":300000,"content":"sensitive-form"}),
        json!({"sha":BASE_BLOB,"encoding":"base64","size":0,"content":"","ignored":"x".repeat(1024 * 1024)}),
    ] {
        let fake = FakeGitHub::start(|_| {
            let mut steps = selection();
            steps.extend([
                tree(BASE_TREE, vec![entry(BASE_BLOB)]),
                tree(MERGE_TREE, vec![]),
                get(&format!("git/blobs/{BASE_BLOB}"), body),
            ]);
            steps
        })
        .await;
        let Some(error) = fake.app.read_pr_manifests(&target()).await.err() else {
            panic!("expected invalid response")
        };
        assert_eq!(error, GitHubAnnotationError::InvalidResponse);
        assert!(!error.to_string().contains("sensitive"));
        fake.finished();
    }
}

#[tokio::test]
async fn mismatched_pr_or_unexpected_write_permission_fails_before_contents_reads() {
    let fake = FakeGitHub::start(|_| {
        let mut pr = pull();
        pr["base"]["repo"]["id"] = json!(90);
        vec![mint_scoped("pull_requests", "read"), get("pulls/42", pr)]
    })
    .await;
    assert!(matches!(
        fake.app.read_pr_manifests(&target()).await,
        Err(GitHubAnnotationError::InvalidResponse)
    ));
    fake.finished();
    let fake = FakeGitHub::start(|_| {
        let mut wrong = mint_scoped("pull_requests", "write");
        wrong.payload = Some(json!({"repository_ids":[93],"permissions":{"pull_requests":"read"}}));
        vec![wrong]
    })
    .await;
    assert!(matches!(
        fake.app.read_pr_manifests(&target()).await,
        Err(GitHubAnnotationError::InvalidResponse)
    ));
    fake.finished();
}
