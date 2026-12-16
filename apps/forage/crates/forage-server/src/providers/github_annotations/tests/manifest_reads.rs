use base64::{Engine, engine::general_purpose::STANDARD};

use super::*;
use crate::providers::github_annotations::pr_inputs::{
    ManifestRead, ManifestUnavailable, hubspot_plan_source::HubspotSourcePin,
};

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

fn hubspot_root() -> Vec<Value> {
    [
        ".terraform.lock.hcl",
        "forest.cue",
        "forest_override.tf",
        "main.tf",
        "properties.tf",
        "providers.tf",
        "variables.tf",
    ]
    .into_iter()
    .map(|path| json!({"path":path,"sha":MERGE_BLOB,"type":"blob","mode":"100644"}))
    .collect()
}

fn plan_source_pin(target: &PrTarget) -> HubspotSourcePin<'_> {
    use forage_core::integrations::github_pr::CommitSha;

    HubspotSourcePin {
        target,
        base: CommitSha::parse(BASE).unwrap(),
        candidate: CommitSha::parse(MERGE).unwrap(),
    }
}

fn plan_source_steps(pr: Value, mut entries: Vec<Value>) -> Vec<Step> {
    entries.push(json!({"path":"docs","sha":BASE_BLOB,"type":"tree","mode":"040000"}));
    vec![
        mint_scoped("pull_requests", "read"),
        get("pulls/42", pr),
        mint_scoped("contents", "read"),
        commit(MERGE, MERGE_TREE, &[BASE, SHA]),
        tree(MERGE_TREE, entries),
    ]
}

#[tokio::test]
async fn the_handoff_app_source_reads_only_hubspot_59_and_rechecks_after_a_revision_move() {
    use forest_hubspot_pr_source::{Revision, Source};

    let repo = RepositoryTarget::new(
        182641193,
        1231994854,
        "understory-io".into(),
        "infrastructure-hubspot".into(),
    )
    .unwrap();
    let revision = Revision {
        base: [0xaa; 20],
        head: [0x55; 20],
        candidate: [0xbb; 20],
    };
    let head = "5555555555555555555555555555555555555555";
    let pull = |base| {
        json!({
            "number":59,"state":"open","mergeable":true,"merge_commit_sha":MERGE,
            "base":{"ref":"main","sha":base,"repo":{"id":1231994854}},
            "head":{"ref":"fixture","sha":head,"repo":{"id":1231994854}}
        })
    };
    let fake = FakeGitHub::start(|_| {
        let path = "/repos/understory-io/infrastructure-hubspot/pulls/59";
        let pr =
            |base| Step::json(Method::GET, path, StatusCode::OK, pull(base)).bearer(PR_READ_TOKEN);
        let mut steps = vec![
            mint_scoped_for(&repo, "pull_requests", "read"),
            pr(BASE),
            mint_scoped_for(&repo, "contents", "read"),
        ];
        steps.extend(
            [
                commit(MERGE, MERGE_TREE, &[BASE, head]),
                tree(MERGE_TREE, hubspot_root()),
            ]
            .into_iter()
            .chain((0..7).map(|_| blob(MERGE_BLOB, b"immutable candidate")))
            .map(|mut step| {
                step.path = step.path.replacen(
                    "/repos/acme/demo/",
                    "/repos/understory-io/infrastructure-hubspot/",
                    1,
                );
                step
            }),
        );
        steps.extend([
            pr(BASE),
            mint_scoped_for(&repo, "pull_requests", "read"),
            pr(BASE),
            mint_scoped_for(&repo, "pull_requests", "read"),
            pr(BASE_BLOB),
        ]);
        steps
    })
    .await;
    let files = Source::read(&fake.app, revision).await.unwrap().unwrap();
    assert_eq!(files["properties.tf"], "immutable candidate");
    assert!(fake.app.is_current(revision).await.unwrap());
    assert!(!fake.app.is_current(revision).await.unwrap());
    fake.finished();
}

#[tokio::test]
async fn hubspot_source_reads_only_the_approved_candidate_and_discards_a_late_base_change() {
    for base_changes in [false, true] {
        let fake = FakeGitHub::start(|_| {
            let mut steps = plan_source_steps(pull(), hubspot_root());
            steps.extend((0..7).map(|_| blob(MERGE_BLOB, b"pinned candidate bytes")));
            let mut latest = pull();
            if base_changes {
                latest["base"]["sha"] = json!(BASE_BLOB);
            }
            steps.push(get("pulls/42", latest));
            steps
        })
        .await;
        let result = fake
            .app
            .read_hubspot_plan_source(plan_source_pin(&target()))
            .await
            .unwrap();
        if base_changes {
            assert!(result.is_none());
        } else {
            let source = result.unwrap();
            assert_eq!(source.base().as_str(), BASE);
            assert_eq!(source.head().as_str(), SHA);
            assert_eq!(source.candidate().as_str(), MERGE);
            let files = source.into_files();
            assert_eq!(files.len(), 7);
            assert_eq!(files["properties.tf"], "pinned candidate bytes");
            assert!(!files.contains_key("docs"));
        }
        fake.finished();
    }
}

#[tokio::test]
async fn hubspot_source_does_not_read_contents_for_a_moved_merge_or_retargeted_pr() {
    for (field, value) in [
        ("/merge_commit_sha", json!(BASE_BLOB)),
        ("/base/ref", json!("dev")),
    ] {
        let fake = FakeGitHub::start(|_| {
            let mut current = pull();
            *current.pointer_mut(field).unwrap() = value;
            vec![
                mint_scoped("pull_requests", "read"),
                get("pulls/42", current),
            ]
        })
        .await;
        assert!(
            fake.app
                .read_hubspot_plan_source(plan_source_pin(&target()))
                .await
                .unwrap()
                .is_none()
        );
        fake.finished();
    }
}

#[tokio::test]
async fn hubspot_source_rejects_an_extra_auto_loaded_file_a_symlink_and_a_missing_file() {
    for invalid in [0, 1, 2] {
        let mut entries = hubspot_root();
        match invalid {
            0 => entries.push(
                json!({"path":"override.tf.json","sha":BASE_BLOB,"type":"blob","mode":"100644"}),
            ),
            1 => entries[0]["mode"] = json!("120000"),
            _ => {
                entries.pop();
            }
        }
        let fake = FakeGitHub::start(|_| plan_source_steps(pull(), entries)).await;
        assert!(matches!(
            fake.app
                .read_hubspot_plan_source(plan_source_pin(&target()))
                .await,
            Err(GitHubAnnotationError::InvalidResponse)
        ));
        fake.finished();
    }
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
