use std::collections::VecDeque;
use std::sync::{Arc, LazyLock, Mutex};

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::Request;
use axum::response::{IntoResponse, Response};
use forage_core::integrations::github_pr::{
    AnnotationView, CommitSha, ForestId, ForestOrigin, Label, ProjectRef, RepositoryTarget,
    Rollout, RouteComparison, RouteSnapshot, render,
};
use serde_json::{Value, json};

use super::*;

mod attempts;
mod manifest_reads;
mod native_metadata;
mod validation_reads;

const SHA: &str = "0123456789abcdef0123456789abcdef01234567";
const TOKEN: &str = "fake-installation-token";
const PR_READ_TOKEN: &str = "fake-pr-read-token";
const CHECKS_READ_TOKEN: &str = "fake-checks-read-token";
const CONTENTS_TOKEN: &str = "fake-contents-token";
const APP_ID: u64 = 7;
const TOKEN_PATH: &str = "/app/installations/13/access_tokens";
const COMMENTS: &str = "/repos/acme/demo/issues/42/comments";
const CHECKS: &str = "/repos/acme/demo/check-runs";

struct Step {
    method: Method,
    path: String,
    payload: Option<Value>,
    bearer: &'static str,
    response: Response,
}

impl Step {
    fn json(method: Method, path: impl Into<String>, status: StatusCode, body: Value) -> Self {
        Self {
            method,
            path: path.into(),
            payload: None,
            bearer: TOKEN,
            response: (status, axum::Json(body)).into_response(),
        }
    }

    fn payload(mut self, body: Value) -> Self {
        self.payload = Some(body);
        self
    }

    fn bearer(mut self, bearer: &'static str) -> Self {
        self.bearer = bearer;
        self
    }

    fn header(mut self, name: &'static str, value: &'static str) -> Self {
        self.response
            .headers_mut()
            .insert(name, HeaderValue::from_static(value));
        self
    }
}

struct FakeGitHub {
    app: GitHubApp,
    remaining: Arc<Mutex<VecDeque<Step>>>,
    task: tokio::task::JoinHandle<()>,
}

impl FakeGitHub {
    async fn start(script: impl FnOnce(&str) -> Vec<Step>) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let remaining = Arc::new(Mutex::new(VecDeque::from(script(&base))));
        let router = Router::new().fallback({
            let remaining = remaining.clone();
            move |request: Request| {
                let remaining = remaining.clone();
                async move {
                    let step = remaining
                        .lock()
                        .unwrap()
                        .pop_front()
                        .expect("unexpected request");
                    assert_eq!(request.method(), step.method);
                    assert_eq!(request.uri().path_and_query().unwrap().as_str(), step.path);
                    let auth = request.headers()["authorization"].to_str().unwrap();
                    if step.path.starts_with("/app/installations/")
                        && step.path.ends_with("/access_tokens")
                    {
                        let bearer = auth.strip_prefix("Bearer ").unwrap();
                        assert_eq!(bearer.split('.').count(), 3);
                    } else {
                        assert_eq!(auth.strip_prefix("Bearer "), Some(step.bearer));
                    }
                    if let Some(expected) = step.payload {
                        let bytes = to_bytes(request.into_body(), 64 * 1024).await.unwrap();
                        assert_eq!(serde_json::from_slice::<Value>(&bytes).unwrap(), expected);
                    }
                    step.response
                }
            }
        });
        let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        static KEY: LazyLock<rsa::RsaPrivateKey> =
            LazyLock::new(|| rsa::RsaPrivateKey::new(&mut rsa::rand_core::OsRng, 1024).unwrap());
        Self {
            app: GitHubApp {
                http: super::super::http(),
                app_id: APP_ID.to_string(),
                slug: "fixture".into(),
                client_id: String::new(),
                client_secret: String::new(),
                webhook_secret: String::new(),
                signing_key: rsa::pkcs1v15::SigningKey::new((*KEY).clone()),
                api_base: base.clone(),
                web_base: base,
            },
            remaining,
            task,
        }
    }

    fn finished(&self) {
        assert!(
            self.remaining.lock().unwrap().is_empty(),
            "expected requests not made"
        );
    }
}

impl Drop for FakeGitHub {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn target() -> PrTarget {
    let repo = RepositoryTarget::new(13, 93, "acme".into(), "demo".into()).unwrap();
    PrTarget::new(repo, 42, SHA.into(), 2).unwrap()
}

fn mint(permission: &str) -> Step {
    mint_scoped(permission, "write")
}

fn mint_scoped(permission: &str, access: &str) -> Step {
    mint_scoped_for(target().repository(), permission, access)
}

fn mint_scoped_for(repo: &RepositoryTarget, permission: &str, access: &str) -> Step {
    let token = match (permission, access) {
        ("pull_requests", "read") => PR_READ_TOKEN,
        ("checks", "read") => CHECKS_READ_TOKEN,
        ("contents", "read") => CONTENTS_TOKEN,
        _ => TOKEN,
    };
    Step::json(
        Method::POST,
        format!("/app/installations/{}/access_tokens", repo.installation_id()),
        StatusCode::CREATED,
        json!({
            "token": token,
            "expires_at": "2099-01-01T00:00:00Z",
            "permissions": { (permission): access, "metadata": "read" },
            "repositories": [{ "id": repo.repository_id(), "full_name": format!("{}/{}", repo.owner(), repo.name()) }]
        }),
    )
    .payload(json!({ "repository_ids": [repo.repository_id()], "permissions": { (permission): access } }))
}

fn list_comments(page: usize, comments: Value) -> Step {
    Step::json(
        Method::GET,
        format!("{COMMENTS}?per_page=100&page={page}"),
        StatusCode::OK,
        comments,
    )
}

fn comment(base: &str, pr: u64, id: u64, app: Option<u64>, body: &str) -> Value {
    json!({
        "id": id,
        "issue_url": format!("{base}/repos/acme/demo/issues/{pr}"),
        "body": body,
        "performed_via_github_app": app.map(|id| json!({ "id": id })),
    })
}

fn list_checks(checks: Value) -> Step {
    let count = checks.as_array().unwrap().len();
    Step::json(
        Method::GET,
        format!("/repos/acme/demo/commits/{SHA}/check-runs?filter=all&per_page=100&page=1"),
        StatusCode::OK,
        json!({ "total_count": count, "check_runs": checks }),
    )
}

fn check(id: u64, app: u64, head_sha: &str, external_id: &str, conclusion: Option<&str>) -> Value {
    json!({
        "id": id,
        "app": { "id": app },
        "head_sha": head_sha,
        "external_id": external_id,
        "status": if conclusion.is_some() { "completed" } else { "in_progress" },
        "conclusion": conclusion,
        "output": { "title": null, "summary": null },
    })
}

fn with_output(mut check: Value, rendered: &RenderedAnnotation<'_>) -> Value {
    check["output"] = json!({
        "title": rendered.check_title(),
        "summary": rendered.check_summary(),
    });
    check
}

fn check_payload(rendered: &RenderedAnnotation<'_>) -> Value {
    json!({
        "status": "in_progress",
        "output": { "title": rendered.check_title(), "summary": rendered.check_summary() },
    })
}

#[tokio::test]
async fn comment_updates_only_the_exact_app_owned_marker_in_this_pr() {
    let target = target();
    let rendered = render(&target, &AnnotationView::Untrusted).unwrap();
    let marker = target.comment_marker();
    let fake = FakeGitHub::start(|base| {
        vec![
            mint("pull_requests"),
            list_comments(
                1,
                json!([
                    comment(base, 42, 1, None, &marker),
                    comment(base, 42, 2, Some(APP_ID + 1), &marker),
                    comment(base, 42, 3, Some(APP_ID), &format!("quoted {marker}")),
                    comment(base, 42, 4, Some(APP_ID), &format!("{marker}\nold body")),
                ]),
            ),
            Step::json(
                Method::PATCH,
                "/repos/acme/demo/issues/comments/4",
                StatusCode::OK,
                comment(base, 42, 4, Some(APP_ID), rendered.comment_body()),
            )
            .payload(json!({ "body": rendered.comment_body() })),
        ]
    })
    .await;
    assert_eq!(
        fake.app
            .upsert_pr_comment(&target, &rendered)
            .await
            .unwrap()
            .get(),
        4
    );
    fake.finished();
}

#[tokio::test]
async fn publisher_honours_a_revoked_mutation_after_refreshing_provider_identity() {
    let target = target();
    let rendered = render(&target, &AnnotationView::Untrusted).unwrap();
    let fake = FakeGitHub::start(|_| {
        vec![
            mint("pull_requests"),
            list_comments(1, json!([])),
            mint("checks"),
            list_checks(json!([])),
        ]
    })
    .await;
    assert_eq!(
        fake.app
            .upsert_guarded_pr_comment(&target, &rendered, async || Ok(false))
            .await,
        Err(GitHubAnnotationError::StalePublication)
    );
    assert_eq!(
        fake.app
            .upsert_guarded_pr_check(&target, &rendered, None, async || Ok(false))
            .await,
        Err(GitHubAnnotationError::StalePublication)
    );
    fake.finished();
}

#[tokio::test]
async fn comment_creates_then_adopts_the_same_provider_reference() {
    let target = target();
    let rendered = render(&target, &AnnotationView::Untrusted).unwrap();
    let fake = FakeGitHub::start(|base| {
        let posted = comment(base, 42, 31, Some(APP_ID), rendered.comment_body());
        vec![
            mint("pull_requests"),
            list_comments(1, json!([])),
            Step::json(Method::POST, COMMENTS, StatusCode::CREATED, posted.clone())
                .payload(json!({ "body": rendered.comment_body() })),
            mint("pull_requests"),
            list_comments(1, json!([posted])),
        ]
    })
    .await;
    for _ in 0..2 {
        assert_eq!(
            fake.app
                .upsert_pr_comment(&target, &rendered)
                .await
                .unwrap()
                .get(),
            31
        );
    }
    fake.finished();
}

#[tokio::test]
async fn successful_comment_writes_with_the_wrong_body_are_ambiguous() {
    let target = target();
    let rendered = render(&target, &AnnotationView::Untrusted).unwrap();
    let fake = FakeGitHub::start(|base| {
        let stale = comment(
            base,
            42,
            31,
            Some(APP_ID),
            &format!("{}\nstale body", target.comment_marker()),
        );
        let payload = json!({ "body": rendered.comment_body() });
        vec![
            mint("pull_requests"),
            list_comments(1, json!([])),
            Step::json(Method::POST, COMMENTS, StatusCode::CREATED, stale.clone())
                .payload(payload.clone()),
            mint("pull_requests"),
            list_comments(1, json!([stale.clone()])),
            Step::json(
                Method::PATCH,
                "/repos/acme/demo/issues/comments/31",
                StatusCode::OK,
                stale,
            )
            .payload(payload),
        ]
    })
    .await;
    for _ in 0..2 {
        assert_eq!(
            fake.app.upsert_pr_comment(&target, &rendered).await,
            Err(GitHubAnnotationError::AmbiguousWrite)
        );
    }
    fake.finished();
}

#[test]
fn http_api_bases_are_allowed_only_for_numeric_loopback_test_fixtures() {
    for base in [
        "https://github.example",
        "http://127.0.0.1:8000",
        "http://[::1]:8000",
    ] {
        assert_eq!(client_for(base).map(|_| ()), Ok(()));
    }
    for base in [
        "http://github.example",
        "http://192.0.2.1:8000",
        "http://localhost:8000",
    ] {
        assert_eq!(
            client_for(base).map(|_| ()),
            Err(GitHubAnnotationError::InvalidApiBase)
        );
    }
}

#[tokio::test]
async fn an_http_hostname_is_rejected_before_minting_even_if_it_names_loopback() {
    let target = target();
    let rendered = render(&target, &AnnotationView::Untrusted).unwrap();
    let mut fake = FakeGitHub::start(|_| vec![]).await;
    fake.app.api_base = fake.app.api_base.replacen("127.0.0.1", "localhost", 1);
    assert_eq!(
        fake.app.upsert_pr_comment(&target, &rendered).await,
        Err(GitHubAnnotationError::InvalidApiBase)
    );
    assert_eq!(
        fake.app.upsert_pr_check(&target, &rendered).await,
        Err(GitHubAnnotationError::InvalidApiBase)
    );
    fake.finished();
}

#[tokio::test]
async fn comment_does_not_create_past_five_full_pages_or_follow_link_urls() {
    let target = target();
    let rendered = render(&target, &AnnotationView::Untrusted).unwrap();
    let fake = FakeGitHub::start(|base| {
        let mut steps = vec![mint("pull_requests")];
        steps.extend((1..=5).map(|page| {
            let batch: Vec<_> = (1..=100)
                .map(|index| {
                    comment(
                        base,
                        42,
                        ((page - 1) * 100 + index) as u64,
                        None,
                        "no marker",
                    )
                })
                .collect();
            list_comments(page, json!(batch))
                .header("link", "<https://never-follow.invalid>; rel=\"next\"")
        }));
        steps
    })
    .await;
    assert_eq!(
        fake.app.upsert_pr_comment(&target, &rendered).await,
        Err(GitHubAnnotationError::ReconciliationLimit)
    );
    fake.finished();
}

#[tokio::test]
async fn a_comment_list_returning_another_pr_fails_closed() {
    let target = target();
    let rendered = render(&target, &AnnotationView::Untrusted).unwrap();
    let fake = FakeGitHub::start(|base| {
        vec![
            mint("pull_requests"),
            list_comments(
                1,
                json!([comment(base, 43, 4, Some(APP_ID), &target.comment_marker())]),
            ),
        ]
    })
    .await;
    assert_eq!(
        fake.app.upsert_pr_comment(&target, &rendered).await,
        Err(GitHubAnnotationError::InvalidResponse)
    );
    fake.finished();
}

fn closed_annotation(target: &PrTarget) -> RenderedAnnotation<'_> {
    render(
        target,
        &AnnotationView::Trusted {
            origin: &ForestOrigin::new("https://forest.example").unwrap(),
            project: ProjectRef {
                organisation: ForestId::new("org").unwrap(),
                project: ForestId::new("project").unwrap(),
            },
            route: Some(RouteComparison {
                target_branch: Label::new("main").unwrap(),
                base_sha: CommitSha::parse(target.head_sha()).unwrap(),
                resolved_at: chrono::DateTime::from_timestamp(0, 0).unwrap(),
                before: RouteSnapshot::NoMatch,
                candidate: RouteSnapshot::NoMatch,
                registered: None,
            }),
            rollout: Rollout::ClosedUnmerged,
        },
    )
    .unwrap()
}

#[tokio::test]
async fn a_second_attempt_cannot_reopen_the_original_deployment_check() {
    use forage_core::integrations::github_pr::MergeState;
    let target = target();
    use forage_core::integrations::github_pr::{PlanView, PreviewPlan, Scope};
    let project = ProjectRef {
        organisation: ForestId::new("org").unwrap(),
        project: ForestId::new("project").unwrap(),
    };
    let view = |state, preview| {
        render(
            &target,
            &AnnotationView::Trusted {
                origin: &ForestOrigin::new("https://forest.example").unwrap(),
                project,
                route: None,
                rollout: Rollout::Merged {
                    merge_sha: CommitSha::parse(&"b".repeat(40)).unwrap(),
                    step: forage_core::integrations::github_pr::PipelineStep::Deploy,
                    plans: &[],
                    preview,
                    state,
                    stages: &[],
                },
            },
        )
        .unwrap()
    };
    let deployed = view(MergeState::Succeeded, None);
    let ambiguous = view(MergeState::AwaitingRelease, None);
    let summary = forest_plan_summary::summarize_plan(
        &json!({"format_version":"1.2","configuration":{},"planned_values":{},"resource_changes":[]}),
        &[1; 32],
        &Default::default(),
    ).unwrap();
    let repaired = view(
        MergeState::Succeeded,
        Some(PreviewPlan {
            scope: Scope {
                project,
                environment: Label::new("test").unwrap(),
                destination: Label::new("test").unwrap(),
                root: None,
            },
            release: ForestId::new("late-preview").unwrap(),
            plan: PlanView::Ready(&summary),
            diff: None,
        }),
    );
    assert!(repaired.comment_body().contains("late-preview"));
    let external = target.external_id();
    let complete = with_output(
        check(55, APP_ID, SHA, &external, Some("success")),
        &deployed,
    );
    let fake = FakeGitHub::start(|base| {
        let preview = comment(
            base,
            42,
            4,
            Some(APP_ID),
            &format!("{}\npreview", target.comment_marker()),
        );
        let path = "/repos/acme/demo/issues/comments/4";
        vec![
            mint("checks"),
            list_checks(json!([check(55, APP_ID, SHA, &external, None)])),
            Step::json(
                Method::PATCH,
                format!("{CHECKS}/55"),
                StatusCode::OK,
                complete.clone(),
            ),
            mint("pull_requests"),
            list_comments(1, json!([preview])),
            Step::json(Method::PATCH, path, StatusCode::BAD_GATEWAY, json!({})),
            mint("checks"),
            list_checks(json!([complete])),
            mint_scoped("checks", "read"),
            list_checks(json!([complete])).bearer(CHECKS_READ_TOKEN),
            mint("checks"),
            list_checks(json!([complete])),
            mint("pull_requests"),
            list_comments(1, json!([preview])),
            Step::json(
                Method::PATCH,
                path,
                StatusCode::OK,
                comment(base, 42, 4, Some(APP_ID), repaired.comment_body()),
            ),
        ]
    })
    .await;
    let guard = || async { Ok(true) };
    assert_eq!(
        fake.app
            .publish_rollout(&target, &deployed, None, guard)
            .await,
        Err(GitHubAnnotationError::AmbiguousWrite)
    );
    assert_eq!(
        fake.app
            .publish_rollout(&target, &ambiguous, None, guard)
            .await,
        Err(GitHubAnnotationError::CompletedCheck)
    );
    assert_eq!(
        fake.app
            .completed_rollout_summary(&target)
            .await
            .unwrap()
            .as_deref(),
        Some(deployed.check_summary())
    );
    fake.app
        .publish_rollout(&target, &repaired, None, guard)
        .await
        .unwrap();
    fake.finished();
}

#[tokio::test]
async fn a_preview_destination_can_update_the_comment_after_the_information_check_completed() {
    use forage_core::integrations::github_pr::{PlanView, PreviewPlan, PreviewState, Scope};

    let target = target();
    let project = ProjectRef {
        organisation: ForestId::new("org").unwrap(),
        project: ForestId::new("project").unwrap(),
    };
    let plan = |destination| PreviewPlan {
        scope: Scope {
            project,
            environment: Label::new("staging").unwrap(),
            destination: Label::new(destination).unwrap(),
            root: None,
        },
        release: ForestId::new("preview-release").unwrap(),
        plan: PlanView::Pending,
        diff: None,
    };
    let summary = forest_plan_summary::summarize_plan(
        &json!({"format_version":"1.2","configuration":{},"planned_values":{},"resource_changes":[]}),
        &[1; 32],
        &Default::default(),
    )
    .unwrap();
    let primary = PreviewPlan {
        plan: PlanView::Ready(&summary),
        ..plan("ledger")
    };
    let view = |state, plans| {
        render(
            &target,
            &AnnotationView::Trusted {
                origin: &ForestOrigin::new("https://forest.example").unwrap(),
                project,
                route: None,
                rollout: Rollout::Open { state, plans },
            },
        )
        .unwrap()
    };
    let first = [primary];
    let expanded = [primary, plan("warehouse")];
    let complete = view(PreviewState::Ready, &first);
    let next = view(PreviewState::Pending, &expanded);
    let mut run = with_output(
        check(55, APP_ID, SHA, &target.external_id(), Some("success")),
        &complete,
    );
    run["details_url"] = json!(next.details_url());
    let fake = FakeGitHub::start(|base| {
        vec![
            mint("checks"),
            list_checks(json!([run])),
            mint("pull_requests"),
            list_comments(
                1,
                json!([comment(base, 42, 4, Some(APP_ID), complete.comment_body())]),
            ),
            Step::json(
                Method::PATCH,
                "/repos/acme/demo/issues/comments/4",
                StatusCode::OK,
                comment(base, 42, 4, Some(APP_ID), next.comment_body()),
            ),
        ]
    })
    .await;
    fake.app
        .publish_rollout(&target, &next, None, || async { Ok(true) })
        .await
        .unwrap();
    fake.finished();
}

#[tokio::test]
async fn check_updates_this_app_and_generation_then_does_not_reopen_it() {
    let target = target();
    let rendered = render(&target, &AnnotationView::Untrusted).unwrap();
    let closed = closed_annotation(&target);
    let external = target.external_id();
    let old = PrTarget::new(target.repository().clone(), 42, SHA.into(), 1).unwrap();
    let active = with_output(check(55, APP_ID, SHA, &external, None), &rendered);
    let complete = with_output(
        check(55, APP_ID, SHA, &external, Some("cancelled")),
        &closed,
    );
    let fake = FakeGitHub::start(|_| {
        vec![
            mint("checks"),
            list_checks(json!([
                check(51, APP_ID, SHA, &old.external_id(), Some("success")),
                check(
                    52,
                    APP_ID,
                    "1123456789abcdef0123456789abcdef01234567",
                    &external,
                    None
                ),
                check(53, APP_ID + 1, SHA, &external, None),
                check(55, APP_ID, SHA, &external, None),
            ])),
            Step::json(
                Method::PATCH,
                format!("{CHECKS}/55"),
                StatusCode::OK,
                active.clone(),
            )
            .payload(check_payload(&rendered)),
            mint("checks"),
            list_checks(json!([active.clone()])),
            mint("checks"),
            list_checks(json!([active])),
            Step::json(
                Method::PATCH,
                format!("{CHECKS}/55"),
                StatusCode::OK,
                complete.clone(),
            )
            .payload(json!({
                "status": "completed", "conclusion": "cancelled",
                "output": { "title": closed.check_title(), "summary": closed.check_summary() },
            })),
            mint("checks"),
            list_checks(json!([complete.clone()])),
            mint("checks"),
            list_checks(json!([complete])),
        ]
    })
    .await;
    for _ in 0..2 {
        assert_eq!(
            fake.app
                .upsert_pr_check(&target, &rendered)
                .await
                .unwrap()
                .get(),
            55
        );
    }
    for _ in 0..2 {
        assert_eq!(
            fake.app
                .upsert_pr_check(&target, &closed)
                .await
                .unwrap()
                .get(),
            55
        );
    }
    assert_eq!(
        fake.app.upsert_pr_check(&target, &rendered).await,
        Err(GitHubAnnotationError::CompletedCheck)
    );
    fake.finished();
}

#[tokio::test]
async fn check_creation_is_bound_to_the_head_and_generation() {
    let target = target();
    let rendered = render(&target, &AnnotationView::Untrusted).unwrap();
    let external = target.external_id();
    let mut payload = check_payload(&rendered);
    payload["name"] = json!("Forest / PR #42 rollout");
    payload["head_sha"] = json!(SHA);
    payload["external_id"] = json!(external);
    let fake = FakeGitHub::start(|_| {
        vec![
            mint("checks"),
            list_checks(json!([])),
            Step::json(
                Method::POST,
                CHECKS,
                StatusCode::CREATED,
                with_output(check(55, APP_ID, SHA, &external, None), &rendered),
            )
            .payload(payload),
        ]
    })
    .await;
    assert_eq!(
        fake.app
            .upsert_pr_check(&target, &rendered)
            .await
            .unwrap()
            .get(),
        55
    );
    fake.finished();
}

#[tokio::test]
async fn a_completed_check_with_stale_or_missing_summary_is_not_acknowledged_or_reopened() {
    let target = target();
    let closed = closed_annotation(&target);
    let complete = with_output(
        check(55, APP_ID, SHA, &target.external_id(), Some("cancelled")),
        &closed,
    );
    let fake = FakeGitHub::start(|_| {
        let mut stale = complete.clone();
        stale["output"]["summary"] = json!("stale summary");
        let mut missing = complete;
        missing["output"]["summary"] = Value::Null;
        vec![
            mint("checks"),
            list_checks(json!([stale])),
            mint("checks"),
            list_checks(json!([missing])),
        ]
    })
    .await;
    for _ in 0..2 {
        assert_eq!(
            fake.app.upsert_pr_check(&target, &closed).await,
            Err(GitHubAnnotationError::CompletedCheck)
        );
    }
    fake.finished();
}

#[tokio::test]
async fn a_successful_check_write_with_the_wrong_output_is_ambiguous() {
    let target = target();
    let rendered = render(&target, &AnnotationView::Untrusted).unwrap();
    let external = target.external_id();
    let fake = FakeGitHub::start(|_| {
        let mut posted = with_output(check(55, APP_ID, SHA, &external, None), &rendered);
        posted["output"]["title"] = json!("wrong title");
        vec![
            mint("checks"),
            list_checks(json!([])),
            Step::json(Method::POST, CHECKS, StatusCode::CREATED, posted),
        ]
    })
    .await;
    assert_eq!(
        fake.app.upsert_pr_check(&target, &rendered).await,
        Err(GitHubAnnotationError::AmbiguousWrite)
    );
    fake.finished();
}

#[tokio::test]
async fn a_broad_installation_token_response_is_rejected_before_publication() {
    let target = target();
    let rendered = render(&target, &AnnotationView::Untrusted).unwrap();
    let fake = FakeGitHub::start(|_| vec![Step::json(Method::POST, TOKEN_PATH, StatusCode::CREATED, json!({
        "token": TOKEN,
        "expires_at": "2099-01-01T00:00:00Z",
        "permissions": { "checks": "write", "members": "read" },
        "repositories": [{ "id": 93, "full_name": "acme/demo" }, { "id": 94, "full_name": "acme/other" }],
    }))]).await;
    assert_eq!(
        fake.app.upsert_pr_check(&target, &rendered).await,
        Err(GitHubAnnotationError::InvalidResponse)
    );
    fake.finished();
}

#[tokio::test]
async fn a_bad_app_id_or_wrong_pr_render_never_mints_a_token() {
    let target = target();
    let rendered = render(&target, &AnnotationView::Untrusted).unwrap();
    let mut fake = FakeGitHub::start(|_| vec![]).await;
    for (installation, repo, owner, name, number, sha, generation) in [
        (14, 93, "acme", "demo", 42, SHA, 2),
        (13, 94, "acme", "demo", 42, SHA, 2),
        (13, 93, "other", "demo", 42, SHA, 2),
        (13, 93, "acme", "other", 42, SHA, 2),
        (13, 93, "acme", "demo", 43, SHA, 2),
        (
            13,
            93,
            "acme",
            "demo",
            42,
            "1123456789abcdef0123456789abcdef01234567",
            2,
        ),
        (13, 93, "acme", "demo", 42, SHA, 3),
    ] {
        let repo = RepositoryTarget::new(installation, repo, owner.into(), name.into()).unwrap();
        let other = PrTarget::new(repo, number, sha.into(), generation).unwrap();
        assert_eq!(
            fake.app.upsert_pr_check(&other, &rendered).await,
            Err(GitHubAnnotationError::RenderTargetMismatch)
        );
        assert_eq!(
            fake.app.upsert_pr_comment(&other, &rendered).await,
            Err(GitHubAnnotationError::RenderTargetMismatch)
        );
    }
    fake.app.app_id = "client-id-not-numeric".into();
    assert_eq!(
        fake.app.upsert_pr_comment(&target, &rendered).await,
        Err(GitHubAnnotationError::InvalidAppId)
    );
    fake.finished();
}

#[tokio::test]
async fn rate_hints_are_typed_and_permission_rejections_do_not_write() {
    let target = target();
    let rendered = render(&target, &AnnotationView::Untrusted).unwrap();
    for (status, headers, body, expected) in [
        (
            StatusCode::FORBIDDEN,
            vec![
                ("x-ratelimit-remaining", "0"),
                ("x-ratelimit-reset", "1797340800"),
            ],
            "private diagnostic",
            GitHubAnnotationError::RateLimited(RateLimit {
                kind: RateLimitKind::Primary,
                retry_after_seconds: None,
                reset_unix_seconds: Some(1797340800),
            }),
        ),
        (
            StatusCode::TOO_MANY_REQUESTS,
            vec![("retry-after", "60")],
            "private diagnostic",
            GitHubAnnotationError::RateLimited(RateLimit {
                kind: RateLimitKind::Secondary,
                retry_after_seconds: Some(60),
                reset_unix_seconds: None,
            }),
        ),
        (
            StatusCode::FORBIDDEN,
            vec![],
            "You have exceeded a secondary rate limit. private diagnostic",
            GitHubAnnotationError::RateLimited(RateLimit {
                kind: RateLimitKind::Secondary,
                retry_after_seconds: None,
                reset_unix_seconds: None,
            }),
        ),
        (
            StatusCode::FORBIDDEN,
            vec![("x-ratelimit-remaining", "20")],
            "private diagnostic",
            GitHubAnnotationError::PermissionDenied,
        ),
    ] {
        let fake = FakeGitHub::start(|_| {
            let failure = Step::json(
                Method::GET,
                format!("{COMMENTS}?per_page=100&page=1"),
                status,
                json!({ "message": body }),
            );
            vec![
                mint("pull_requests"),
                headers
                    .into_iter()
                    .fold(failure, |step, (name, value)| step.header(name, value)),
            ]
        })
        .await;
        let err = fake
            .app
            .upsert_pr_comment(&target, &rendered)
            .await
            .unwrap_err();
        assert_eq!(err, expected);
        assert!(!format!("{err} {err:?}").contains("private diagnostic"));
        fake.finished();
    }
}

#[tokio::test]
async fn malformed_reads_and_ambiguous_writes_are_distinct_and_not_retried() {
    let target = target();
    let rendered = render(&target, &AnnotationView::Untrusted).unwrap();
    let fake =
        FakeGitHub::start(|base| {
            vec![
                mint("pull_requests"),
                list_comments(1, json!({ "private": "unexpected shape" })),
                mint("pull_requests"),
                list_comments(1, json!([])),
                Step::json(
                    Method::POST,
                    COMMENTS,
                    StatusCode::BAD_GATEWAY,
                    json!({"message": TOKEN}),
                ),
                mint("pull_requests"),
                list_comments(1, json!([])),
                Step::json(
                    Method::POST,
                    COMMENTS,
                    StatusCode::CREATED,
                    comment(base, 42, 0, Some(APP_ID), rendered.comment_body()),
                ),
                mint("pull_requests"),
                list_comments(1, json!([])),
                Step {
                    method: Method::POST,
                    path: COMMENTS.into(),
                    payload: None,
                    bearer: TOKEN,
                    response: Response::new(Body::from_stream(futures_util::stream::iter([
                        Err::<String, _>(std::io::Error::other("connection lost after write")),
                    ]))),
                },
            ]
        })
        .await;
    assert_eq!(
        fake.app.upsert_pr_comment(&target, &rendered).await,
        Err(GitHubAnnotationError::InvalidResponse)
    );
    for _ in 0..3 {
        let error = fake
            .app
            .upsert_pr_comment(&target, &rendered)
            .await
            .unwrap_err();
        assert_eq!(error, GitHubAnnotationError::AmbiguousWrite);
        assert!(!format!("{error} {error:?}").contains(TOKEN));
    }
    fake.finished();
}

#[tokio::test]
async fn check_does_not_create_when_github_reports_more_runs_than_were_read() {
    let target = target();
    let rendered = render(&target, &AnnotationView::Untrusted).unwrap();
    let fake = FakeGitHub::start(|_| {
        let mut steps = vec![mint("checks")];
        steps.extend((1..=5).map(|page| {
            Step::json(
                Method::GET,
                format!(
                    "/repos/acme/demo/commits/{SHA}/check-runs?filter=all&per_page=100&page={page}"
                ),
                StatusCode::OK,
                json!({ "total_count": 501, "check_runs": [] }),
            )
        }));
        steps
    })
    .await;
    assert_eq!(
        fake.app.upsert_pr_check(&target, &rendered).await,
        Err(GitHubAnnotationError::ReconciliationLimit)
    );
    fake.finished();
}

#[tokio::test]
async fn a_lost_reconciliation_response_does_not_write() {
    let target = target();
    let rendered = render(&target, &AnnotationView::Untrusted).unwrap();
    let fake =
        FakeGitHub::start(|_| {
            vec![
                mint("pull_requests"),
                Step {
                    method: Method::GET,
                    path: format!("{COMMENTS}?per_page=100&page=1"),
                    payload: None,
                    bearer: TOKEN,
                    response: Response::new(Body::from_stream(futures_util::stream::iter([
                        Err::<String, _>(std::io::Error::other("connection lost during list")),
                    ]))),
                },
            ]
        })
        .await;
    assert_eq!(
        fake.app.upsert_pr_comment(&target, &rendered).await,
        Err(GitHubAnnotationError::Transport)
    );
    fake.finished();
}

#[tokio::test]
async fn a_mutation_redirect_is_never_followed_or_replayed() {
    let target = target();
    let rendered = render(&target, &AnnotationView::Untrusted).unwrap();
    let fake = FakeGitHub::start(|_| {
        vec![
            mint("pull_requests"),
            list_comments(1, json!([])),
            Step::json(
                Method::POST,
                COMMENTS,
                StatusCode::TEMPORARY_REDIRECT,
                json!(null),
            )
            .header("location", "/another-repository"),
        ]
    })
    .await;
    assert_eq!(
        fake.app.upsert_pr_comment(&target, &rendered).await,
        Err(GitHubAnnotationError::AmbiguousWrite)
    );
    fake.finished();
}
