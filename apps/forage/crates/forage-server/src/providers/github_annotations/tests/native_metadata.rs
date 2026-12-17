use super::*;
use crate::providers::github_annotations::pr_inputs::native::{
    NativeContents, PrDetails, PrRevision,
};

const PARENT: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const MERGE: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const EARLIER_BASE: &str = "cccccccccccccccccccccccccccccccccccccccc";
const TREE: &str = "dddddddddddddddddddddddddddddddddddddddd";
const PULLS: &str = "/repos/acme/demo/commits/0123456789abcdef0123456789abcdef01234567/pulls";
const RECENT_PULLS: &str =
    "/repos/acme/demo/pulls?state=closed&base=main&sort=updated&direction=desc&per_page=10";

fn sha(value: &str) -> CommitSha {
    CommitSha::parse(value).unwrap()
}

fn contents() -> Vec<Step> {
    vec![
        mint_scoped("contents", "read"),
        Step::json(
            Method::GET,
            "/repos/acme/demo",
            StatusCode::OK,
            json!({"id":93,"full_name":"acme/demo","owner":{"id":5}}),
        )
        .bearer(CONTENTS_TOKEN),
    ]
}

async fn open(fake: &FakeGitHub) -> NativeContents<'_> {
    fake.app
        .native_contents(target().repository(), 5)
        .await
        .unwrap()
        .unwrap()
}

fn commit(body: Value) -> Step {
    Step::json(
        Method::GET,
        format!("/repos/acme/demo/commits/{SHA}?per_page=1"),
        StatusCode::OK,
        body,
    )
    .bearer(CONTENTS_TOKEN)
}

fn pulls(status: StatusCode, body: Value) -> Step {
    Step::json(Method::GET, PULLS, status, body).bearer(PR_READ_TOKEN)
}

fn recent_pulls(status: StatusCode, body: Value) -> Step {
    Step::json(Method::GET, RECENT_PULLS, status, body).bearer(PR_READ_TOKEN)
}

fn pull(number: u64, merged_as: &str, base: &str, repository: u64) -> Value {
    json!({
        "number":number,"title":format!("Change {number}"),"merge_commit_sha":merged_as,
        "merged_at":"2026-12-10T09:00:00Z",
        "html_url":"https://untrusted.invalid/never-used",
        "user":{"login":"octo-author","id":1001},
        "head":{"ref":format!("feature/{number}"),"repo":{"id":repository}},
        "base":{"ref":base,"repo":{"id":repository}}
    })
}

async fn merged_pull_request(steps: Vec<Step>) -> Result<Option<PrDetails>, GitHubAnnotationError> {
    let fake = FakeGitHub::start(|_| steps).await;
    let found = fake
        .app
        .native_merged_pull_request(target().repository(), "main", sha(SHA))
        .await;
    fake.finished();
    found
}

#[tokio::test]
async fn a_commit_read_keeps_the_message_identities_and_first_parent() {
    let fake = FakeGitHub::start(|_| {
        let mut steps = contents();
        steps.push(commit(json!({
            "sha":SHA,
            "commit":{
                "message":"feat: ledger\n\nLonger body",
                "author":{"name":"Octo Author","email":"author@example.com","date":"2026-01-01T00:00:00Z"},
                "committer":{"name":"GitHub","email":"noreply@github.com"}
            },
            "author":{"login":"octo-author","id":1001},
            "committer":{},
            "parents":[{"sha":PARENT},{"sha":MERGE}],
            "files":[{"filename":"main.tf","patch":"@@ never read"}]
        })));
        steps
    })
    .await;
    let details = open(&fake).await.commit_details(sha(SHA)).await.unwrap();
    assert_eq!(details.message, "feat: ledger\n\nLonger body");
    assert_eq!(details.author.name.as_deref(), Some("Octo Author"));
    assert_eq!(details.author.email.as_deref(), Some("author@example.com"));
    let linked = details.author.account.unwrap();
    assert_eq!((linked.login.as_str(), linked.id), ("octo-author", 1001));
    assert_eq!(details.committer.name.as_deref(), Some("GitHub"));
    assert_eq!(details.committer.account, None);
    assert_eq!(details.first_parent, Some(sha(PARENT)));
    fake.finished();
}

#[tokio::test]
async fn a_commit_read_for_another_commit_or_with_missing_fields_describes_nothing() {
    let fake = FakeGitHub::start(|_| {
        let mut steps = contents();
        steps.push(commit(json!({"sha":PARENT,"commit":{"message":"other"}})));
        steps.push(commit(
            json!({"sha":SHA,"commit":{"message":7,"author":"nobody"},"author":null,"parents":"none"}),
        ));
        steps
    })
    .await;
    let contents = open(&fake).await;
    for _ in 0..2 {
        assert_eq!(
            contents.commit_details(sha(SHA)).await.unwrap(),
            Default::default()
        );
    }
    fake.finished();
}

#[tokio::test]
async fn a_push_names_only_the_pull_request_merged_into_this_branch_as_this_commit() {
    let found = merged_pull_request(vec![
        mint_scoped("pull_requests", "read"),
        pulls(
            StatusCode::OK,
            json!([
                pull(1, MERGE, "main", 93),
                pull(2, SHA, "release", 93),
                pull(3, SHA, "main", 94),
                {"number":"malformed"},
                {"number":6,"merge_commit_sha":SHA,"merged_at":null,"base":{"ref":"main","repo":{"id":93}}},
                pull(4, SHA, "main", 93),
            ]),
        ),
    ])
    .await
    .unwrap()
    .unwrap();
    assert_eq!(found.number, 4);
    assert_eq!(found.title.as_deref(), Some("Change 4"));
    assert_eq!(found.author.unwrap().login, "octo-author");
    assert_eq!(found.branch.as_deref(), Some("feature/4"));

    let ambiguous = merged_pull_request(vec![
        mint_scoped("pull_requests", "read"),
        pulls(
            StatusCode::OK,
            json!([pull(4, SHA, "main", 93), pull(5, SHA, "main", 93)]),
        ),
    ])
    .await;
    assert_eq!(ambiguous, Ok(None));
}

#[tokio::test]
async fn a_fresh_merge_can_be_verified_before_github_indexes_the_commit_association() {
    let mut unmerged = pull(6, SHA, "main", 93);
    unmerged["merged_at"] = Value::Null;
    let unrelated = [
        pull(1, MERGE, "main", 93),
        pull(2, SHA, "other", 93),
        pull(3, SHA, "main", 94),
        unmerged,
    ];
    for (records, expected) in [
        (json!([pull(4, SHA, "main", 93)]), Some(4)),
        (json!(unrelated), None),
        (
            json!([pull(4, SHA, "main", 93), pull(5, SHA, "main", 93)]),
            None,
        ),
    ] {
        let found = merged_pull_request(vec![
            mint_scoped("pull_requests", "read"),
            pulls(StatusCode::OK, json!([])),
            recent_pulls(StatusCode::OK, records),
        ])
        .await
        .unwrap();
        assert_eq!(found.map(|pr| pr.number), expected);
    }
}

#[tokio::test]
async fn a_rate_limited_fallback_leaves_the_push_plan_manual() {
    let found = merged_pull_request(vec![
        mint_scoped("pull_requests", "read"),
        pulls(StatusCode::OK, json!([])),
        recent_pulls(StatusCode::TOO_MANY_REQUESTS, json!({"message":"limited"}))
            .header("retry-after", "30"),
    ])
    .await;
    assert_eq!(found, Ok(None));
}

#[tokio::test]
async fn a_refused_pull_request_lookup_names_nobody_and_only_a_retryable_failure_escapes() {
    let message = json!({"message":"refused"});
    for refusal in [
        pulls(StatusCode::NOT_FOUND, message.clone()),
        pulls(StatusCode::FORBIDDEN, message.clone()),
        pulls(StatusCode::UNPROCESSABLE_ENTITY, message.clone()),
        pulls(StatusCode::INTERNAL_SERVER_ERROR, message.clone()),
        pulls(StatusCode::OK, json!({"not":"a list"})),
    ] {
        let found = merged_pull_request(vec![mint_scoped("pull_requests", "read"), refusal]).await;
        assert_eq!(found, Ok(None));
    }
    let denied = Step::json(
        Method::POST,
        TOKEN_PATH,
        StatusCode::FORBIDDEN,
        message.clone(),
    );
    assert_eq!(merged_pull_request(vec![denied]).await, Ok(None));

    let limited = merged_pull_request(vec![
        mint_scoped("pull_requests", "read"),
        pulls(StatusCode::TOO_MANY_REQUESTS, message).header("retry-after", "30"),
    ])
    .await;
    assert!(matches!(
        limited,
        Err(GitHubAnnotationError::RateLimited(_))
    ));
}

fn open_pull(head: &str, base: &str, merge: &str, status: StatusCode) -> Step {
    Step::json(
        Method::GET,
        "/repos/acme/demo/pulls/42",
        status,
        json!({
            "number":42, "state":"open", "mergeable":true, "merge_commit_sha":merge,
            "base":{"ref":"main","sha":base,"repo":{"id":93}},
            "head":{"ref":"topic","sha":head,"repo":{"id":94}}
        }),
    )
    .bearer(PR_READ_TOKEN)
}

#[tokio::test]
async fn a_prepared_proposal_uses_the_current_head_even_when_it_is_from_a_fork() {
    let fake = FakeGitHub::start(|_| {
        vec![
            mint_scoped("pull_requests", "read"),
            open_pull(SHA, PARENT, MERGE, StatusCode::OK),
            mint_scoped("pull_requests", "read"),
            open_pull(EARLIER_BASE, PARENT, MERGE, StatusCode::OK),
        ]
    })
    .await;
    let target = target();
    let repository = target.repository();
    let pull = fake
        .app
        .prepared_preview_pull(repository, 42, sha(SHA))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(pull.head, sha(SHA));
    assert_eq!(pull.branch, "main");
    assert!(
        fake.app
            .prepared_preview_has_parents(repository, sha(SHA), &pull)
            .await
            .unwrap()
    );
    assert!(
        fake.app
            .prepared_preview_pull(repository, 42, sha(SHA))
            .await
            .unwrap()
            .is_none()
    );
    fake.finished();
}

#[tokio::test]
async fn a_prepared_proposal_rejects_a_missing_pull_and_a_cached_merge_of_either_parent() {
    let missing = FakeGitHub::start(|_| {
        vec![
            mint_scoped("pull_requests", "read"),
            open_pull(SHA, PARENT, MERGE, StatusCode::NOT_FOUND),
        ]
    })
    .await;
    let target = target();
    let repository = target.repository();
    assert!(
        missing
            .app
            .prepared_preview_pull(repository, 42, sha(SHA))
            .await
            .unwrap()
            .is_none()
    );
    missing.finished();

    for (first, second, current) in [
        (PARENT, SHA, true),
        (EARLIER_BASE, SHA, false),
        (PARENT, EARLIER_BASE, false),
    ] {
        let fake = FakeGitHub::start(|_| {
            vec![
                mint_scoped("pull_requests", "read"),
                open_pull(SHA, PARENT, MERGE, StatusCode::OK),
                mint_scoped("contents", "read"),
                Step::json(
                    Method::GET,
                    format!("/repos/acme/demo/git/commits/{MERGE}"),
                    StatusCode::OK,
                    json!({"sha":MERGE,"tree":{"sha":TREE},
                        "parents":[{"sha":first},{"sha":second}]}),
                )
                .bearer(CONTENTS_TOKEN),
            ]
        })
        .await;
        let pull = fake
            .app
            .prepared_preview_pull(repository, 42, sha(MERGE))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(pull.head, sha(SHA));
        assert_eq!(
            fake.app
                .prepared_preview_has_parents(repository, sha(MERGE), &pull)
                .await
                .unwrap(),
            current,
        );
        fake.finished();
    }
}

#[tokio::test]
async fn a_webhook_can_arrive_before_github_computes_the_test_merge() {
    let fake = FakeGitHub::start(|_| {
        let read = |mergeable: Option<bool>| {
            Step::json(
                Method::GET,
                "/repos/acme/demo/pulls/42",
                StatusCode::OK,
                json!({
                    "number":42, "state":"open", "mergeable":mergeable,
                    "merge_commit_sha":mergeable.map(|_| MERGE),
                    "base":{"ref":"main","sha":PARENT,"repo":{"id":93}},
                    "head":{"ref":"feature/ledger","sha":SHA,"repo":{"id":93}}
                }),
            )
            .bearer(PR_READ_TOKEN)
        };
        vec![
            mint_scoped("pull_requests", "read"),
            read(None),
            read(Some(true)),
            mint_scoped("contents", "read"),
            Step::json(
                Method::GET,
                format!("/repos/acme/demo/git/commits/{MERGE}"),
                StatusCode::OK,
                json!({"sha":MERGE,"tree":{"sha":TREE},
                    "parents":[{"sha":PARENT},{"sha":SHA}]}),
            )
            .bearer(CONTENTS_TOKEN),
        ]
    })
    .await;
    let result = fake
        .app
        .native_pr_revision(&target(), "main", sha(PARENT))
        .await
        .unwrap();
    assert!(matches!(result, PrRevision::Current(revision, _) if revision.candidate == sha(MERGE)));
    fake.finished();
}

#[tokio::test]
async fn a_preview_revision_keeps_githubs_merge_on_an_earlier_commit_of_the_branch_and_its_details()
{
    for (user, author, ancestry) in [
        (
            json!({"login":"octo-author","id":1001}),
            Some("octo-author"),
            "ahead",
        ),
        (json!("unexpected"), None, "ahead"),
        (json!("unexpected"), None, "diverged"),
    ] {
        let fake = FakeGitHub::start(|_| {
            vec![
                mint_scoped("pull_requests", "read"),
                Step::json(
                    Method::GET,
                    "/repos/acme/demo/pulls/42",
                    StatusCode::OK,
                    json!({
                        "number":42,"state":"open","mergeable":true,"merge_commit_sha":MERGE,
                        "title":"Move the ledger","user":user,
                        "base":{"ref":"main","sha":PARENT,"repo":{"id":93}},
                        "head":{"ref":"feature/ledger","sha":SHA,"repo":{"id":93}}
                    }),
                )
                .bearer(PR_READ_TOKEN),
                mint_scoped("contents", "read"),
                Step::json(
                    Method::GET,
                    format!("/repos/acme/demo/git/commits/{MERGE}"),
                    StatusCode::OK,
                    json!({"sha":MERGE,"tree":{"sha":TREE},
                        "parents":[{"sha":EARLIER_BASE},{"sha":SHA}]}),
                )
                .bearer(CONTENTS_TOKEN),
                Step::json(
                    Method::GET,
                    format!("/repos/acme/demo/compare/{EARLIER_BASE}...{PARENT}"),
                    StatusCode::OK,
                    json!({"status": ancestry}),
                )
                .bearer(CONTENTS_TOKEN),
            ]
        })
        .await;
        let found = fake
            .app
            .native_pr_revision(&target(), "main", sha(PARENT))
            .await
            .unwrap();
        fake.finished();
        let PrRevision::Current(revision, details) = found else {
            assert!(matches!(found, PrRevision::Pending) && ancestry == "diverged");
            continue;
        };
        assert_eq!(ancestry, "ahead");
        assert!(revision.candidate == sha(MERGE) && revision.head == sha(SHA));
        assert!(revision.base == sha(EARLIER_BASE));
        assert_eq!(details.number, 42);
        assert_eq!(details.title.as_deref(), Some("Move the ledger"));
        assert_eq!(details.author.map(|a| a.login).as_deref(), author);
        assert_eq!(details.branch.as_deref(), Some("feature/ledger"));
    }
}
