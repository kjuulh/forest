use forage_core::integrations::github_pr::{CheckConclusion, CheckState};
use forage_core::integrations::{Integration, IntegrationType};
use forage_core::platform::{PipelineRunStageState, ReleaseStepState};
use forage_grpc::{Destination, DestinationType, Project, Ref, Source};
use serde_json::json;

use super::super::route::{PR_NUMBER, PUSH};
use super::*;

const HEAD: &str = "0123456789abcdef0123456789abcdef01234567";
const BASE: &str = "1123456789abcdef0123456789abcdef01234567";
const MERGE: &str = "2123456789abcdef0123456789abcdef01234567";

fn destination() -> Destination {
    Destination {
        name: "ledger".into(),
        environment: "staging".into(),
        organisation: "tenant".into(),
        r#type: Some(DestinationType {
            organisation: "forest".into(),
            name: "terraform".into(),
            version: 1,
            ..Default::default()
        }),
        metadata: [
            (
                "forest_github_source".into(),
                json!({"project":"infra-ledger","repository":"owner/infra-ledger",
                    "repository_id":87,"branch":"main"})
                .to_string(),
            ),
            (
                "forest_release_project_id".into(),
                "72805b3c-bb64-44da-a897-d3e1ef2eef98".into(),
            ),
        ]
        .into(),
        ..Default::default()
    }
}

fn counts(action: &str) -> String {
    let plan = json!({"format_version":"1.2","configuration":{},"planned_values":{},
        "resource_changes":[{"address":"example.one","type":"example","name":"one","change":{"actions":[action]}}]});
    let summary =
        forest_plan_summary::summarize_plan(&plan, &[1; 32], &Default::default()).unwrap();
    serde_json::to_string(&summary).unwrap()
}

fn annotation(id: &str, source: &str, sha: &str) -> Artifact {
    Artifact {
        id: id.into(),
        artifact_id: format!("upload-{id}"),
        slug: format!("slug-{id}"),
        created_at: "2026-12-16T12:00:00Z".into(),
        project: Some(Project {
            organisation: "tenant".into(),
            project: "infra-ledger".into(),
            ..Default::default()
        }),
        source: Some(Source {
            source_type: Some(source.into()),
            ..Default::default()
        }),
        r#ref: Some(Ref {
            commit_sha: sha.into(),
            branch: Some("main".into()),
            repo_url: Some("https://github.com/owner/infra-ledger".into()),
            ..Default::default()
        }),
        ..Default::default()
    }
}

fn proposed(id: &str, number: u64, candidate: &str) -> Artifact {
    let mut a = annotation(id, PREVIEW, candidate);
    a.metadata.insert(MARKER_KEY.into(), "proposed".into());
    a.metadata.insert(PR_NUMBER.into(), number.to_string());
    a
}

fn configured(destination: &Destination) -> Route<'_> {
    Route::configured(destination, "tenant", |owner, installation| {
        (owner == "owner" && installation.is_none()).then_some(47)
    })
    .unwrap()
}

fn target(route: &Route<'_>, number: u64) -> PrTarget {
    PrTarget::new(route.repository.clone(), number, HEAD.into(), GENERATION)
        .unwrap()
        .for_project(route.project_name())
        .unwrap()
}

const PROJECT: PreviewProject<'_> = PreviewProject {
    organisation: "tenant",
    name: "infra-ledger",
};

const LEDGER: PreviewScope<'_> = PreviewScope {
    environment: "staging",
    destination: "ledger",
};

fn render_fixture<'t>(target: &'t PrTarget, a: &Artifact) -> RenderedAnnotation<'t> {
    let output = PreviewOutput::read(a, None, LEDGER);
    let project = PROJECT.reference().unwrap();
    let plan = output
        .plan(project, ForestId::new(&a.slug).unwrap())
        .unwrap();
    render_proposal(&origin(), project, target, &[plan]).unwrap()
}

fn origin() -> ForestOrigin {
    ForestOrigin::new("https://forest.example")
        .unwrap()
        .with_configured_pipeline_images(b"test key")
}

fn event(resource: &str, action: &str, id: &str, metadata: &[(&str, &str)]) -> OrgEvent {
    OrgEvent {
        organisation: "tenant".into(),
        project: "infra-ledger".into(),
        resource_type: resource.into(),
        action: action.into(),
        resource_id: id.into(),
        metadata: metadata
            .iter()
            .map(|(k, v)| ((*k).into(), (*v).into()))
            .collect(),
        ..Default::default()
    }
}

#[test]
fn forest_events_name_a_release_never_a_repository() {
    assert_eq!(
        wake(&event("release", "created", "intent-1", &[])),
        Some(Wake::Intent("intent-1"))
    );
    assert_eq!(
        wake(&event("pipeline", "stage_changed", "intent-1", &[])),
        Some(Wake::Intent("intent-1"))
    );
    assert_eq!(
        wake(&event(
            "approval",
            "approved",
            "approval-9",
            &[("intent_id", "intent-1")]
        )),
        Some(Wake::Intent("intent-1"))
    );
    assert_eq!(
        wake(&event("approval", "approved", "approval-9", &[])),
        None
    );
    let plan = [("environment", "staging"), ("destination", "ledger")];
    assert_eq!(
        wake(&event(
            "github_pr_observation",
            "preview_plan_updated",
            "712",
            &plan
        )),
        Some(Wake::Preview {
            number: 712,
            scope: LEDGER,
            annotation_id: None,
        })
    );
    for (resource, action, id) in [
        ("github_pr_observation", "pull_request", "712"),
        ("github_pr_observation", "preview_plan_updated", "0"),
        ("github_pr_observation", "preview_plan_updated", "main"),
        ("artifact", "created", "upload"),
        ("release", "created", ""),
    ] {
        assert_eq!(wake(&event(resource, action, id, &plan)), None);
    }
    let mut unscoped = event("release", "created", "intent-1", &[]);
    unscoped.project.clear();
    assert_eq!(wake(&unscoped), None);
}

#[test]
fn only_an_admitted_proposal_of_this_source_selects_a_pull_request() {
    let ours = proposed("a", 712, MERGE);
    let found = proposal(PROJECT, &ours).unwrap();
    assert_eq!((found.number, found.candidate.as_str()), (712, MERGE));

    let altered = |key: &str, value: Option<&str>| {
        let mut a = ours.clone();
        match value {
            Some(value) => a.metadata.insert(key.into(), value.into()),
            None => a.metadata.remove(key),
        };
        a
    };
    for other in [
        altered(MARKER_KEY, Some("hubspot")),
        altered(MARKER_KEY, None),
        altered(PR_NUMBER, Some("0")),
        altered(PR_NUMBER, None),
        Artifact {
            source: Some(Source {
                source_type: Some("cli".into()),
                ..Default::default()
            }),
            ..ours.clone()
        },
    ] {
        assert!(proposal(PROJECT, &other).is_none());
    }
    assert!(proposal(PROJECT, &annotation("p", PUSH, MERGE)).is_none());
    let mut foreign = ours.clone();
    foreign.project.as_mut().unwrap().organisation = "another-tenant".into();
    assert!(proposal(PROJECT, &foreign).is_none());
    let mut without_repo = ours.clone();
    without_repo.r#ref.as_mut().unwrap().repo_url = None;
    assert!(proposal(PROJECT, &without_repo).is_none());
    let mut invalid_sha = ours;
    invalid_sha.r#ref.as_mut().unwrap().commit_sha = "not-a-commit".into();
    assert!(proposal(PROJECT, &invalid_sha).is_none());
}

#[test]
fn late_stale_uploads_do_not_hide_current_plans_from_separate_annotations() {
    let mut other_repo = proposed("other-repo", 712, HEAD);
    other_repo.r#ref.as_mut().unwrap().repo_url = Some("https://github.com/owner/other".into());
    let mut new = proposed("new", 712, MERGE);
    new.r#ref.as_mut().unwrap().repo_url = Some("git@github.com:Owner/INFRA-LEDGER.git".into());
    let newest_first = [
        other_repo,
        proposed("other-pr", 713, MERGE),
        proposed("late-stale", 712, BASE),
        new,
        proposed("head", 712, HEAD),
        proposed("previous", 712, MERGE),
        proposed("old", 712, BASE),
    ];
    let plan = [
        ("environment", "staging"),
        ("destination", "ledger"),
        ("annotation_id", "old"),
    ];
    let event = event(
        "github_pr_observation",
        "preview_plan_updated",
        "712",
        &plan,
    );
    let Some(Wake::Preview {
        number,
        annotation_id: Some(id),
        ..
    }) = wake(&event)
    else {
        panic!("preview event lost its annotation identity");
    };
    let seed = preview_event_proposal(PROJECT, &newest_first, id, number).unwrap();
    let another = PreviewScope {
        environment: "staging",
        destination: "another",
    };
    let intent = |annotation: &Artifact, scope: PreviewScope<'_>| {
        let mut i = pipeline(&[]);
        i.artifact_id = annotation.artifact_id.clone();
        i.steps.push(ReleaseStepState {
            release_id: annotation.id.clone(),
            destination_name: scope.destination.into(),
            environment: scope.environment.into(),
            status: "SUCCEEDED".into(),
            stage_id: None,
            queued_at: None,
            assigned_at: None,
            started_at: None,
            completed_at: None,
            error_message: None,
        });
        i
    };
    let intents = [
        intent(&newest_first[2], LEDGER),
        intent(&newest_first[3], LEDGER),
        intent(&newest_first[4], another),
        intent(&newest_first[5], LEDGER),
        intent(&newest_first[0], LEDGER),
        intent(&newest_first[1], LEDGER),
    ];
    let current = || {
        newest_first
            .iter()
            .filter_map(|a| proposal(PROJECT, a))
            .filter(|p| {
                same_pull("https://github.com", &seed, p)
                    && current_proposal(
                        p,
                        CommitSha::parse(HEAD).unwrap(),
                        Some(CommitSha::parse(MERGE).unwrap()),
                    )
            })
    };
    let assert_winners = |intents, hint| {
        let winners = latest_preview_plans(PROJECT, current(), intents, Some(hint), |_, _| true);
        assert_eq!(winners.len(), 2);
        assert_eq!(winners[&LEDGER].id, "new");
        assert_eq!(winners[&another].id, "head");
    };
    let reversed: Vec<_> = intents.iter().rev().cloned().collect();
    assert_winners(&intents[..], ("head", another));
    assert_winners(&reversed, ("new", LEDGER));
    assert!(preview_event_proposal(PROJECT, &newest_first, id, 713).is_none());
    assert!(preview_event_proposal(PROJECT, &newest_first, "missing", number).is_none());
}

#[test]
fn a_ready_destination_cannot_pass_a_different_destinations_required_check() {
    let dest = destination();
    let target = target(&configured(&dest), 712);
    let mut annotation = proposed("prepared", 712, HEAD);
    let another = PreviewScope {
        environment: "staging",
        destination: "another",
    };
    annotation
        .metadata
        .insert(PLAN_STATE_KEY.into(), "ready".into());
    annotation
        .metadata
        .insert(PLAN_SUMMARY_KEY.into(), counts("update"));
    let stored = json!({"staging": {"ledger": {"state": "ready", "summary": counts("update")}}});
    annotation
        .metadata
        .insert(PLAN_RESULTS_KEY.into(), stored.to_string());
    let proposed = proposal(PROJECT, &annotation).unwrap();
    let mut intent = pipeline(&[]);
    intent.artifact_id = annotation.artifact_id.clone();
    intent.steps = ["ledger", "another", "ledger"]
        .map(|name| ReleaseStepState {
            release_id: format!("step-{name}"),
            stage_id: None,
            destination_name: name.into(),
            environment: "staging".into(),
            status: "PENDING".into(),
            queued_at: None,
            assigned_at: None,
            started_at: None,
            completed_at: None,
            error_message: None,
        })
        .into();
    let intents = [intent];
    let scopes = preview_scopes(PROJECT, &proposed, &intents, Some(LEDGER));
    assert_eq!(scopes, [another, LEDGER]);

    let project = PROJECT.reference().unwrap();
    let release = ForestId::new(&annotation.slug).unwrap();
    let results = scoped_preview_results(&annotation);
    let outputs: Vec<_> = scopes
        .into_iter()
        .map(|scope| PreviewOutput::read(&annotation, results.as_ref(), scope))
        .collect();
    let plans: Vec<_> = outputs
        .iter()
        .map(|output| output.plan(project, release).unwrap())
        .collect();
    let pending = render_proposal(&origin(), project, &target, &plans[..1]).unwrap();
    assert_eq!(
        preview_gate_status(pending.check_state()),
        ("in_progress", None)
    );
    let ready = render_proposal(&origin(), project, &target, &plans[1..]).unwrap();
    assert_eq!(
        preview_gate_status(ready.check_state()),
        ("completed", Some("success"))
    );
    let comment = render_proposal(&origin(), project, &target, &plans).unwrap();
    assert_eq!(comment.check_state(), CheckState::InProgress);
    for dest in ["ledger", "another"] {
        assert!(comment.comment_body().contains(dest));
    }
}

#[test]
fn a_proposal_publishes_counts_and_its_own_run_without_plan_text() {
    let destination = destination();
    let route = configured(&destination);
    let target = target(&route, 712);
    let mut a = proposed("a", 712, HEAD);

    let pending = render_fixture(&target, &a);
    assert_eq!(pending.check_state(), CheckState::InProgress);
    assert_eq!(pending.check_title(), "Preview pending");

    a.metadata.insert(PLAN_STATE_KEY.into(), "ready".into());
    a.metadata.insert(PLAN_SUMMARY_KEY.into(), counts("update"));
    let ready = render_fixture(&target, &a);
    assert_eq!(
        ready.check_state(),
        CheckState::Completed(CheckConclusion::Success)
    );
    assert_eq!(
        ready.details_url(),
        Some("https://forest.example/orgs/tenant/projects/infra-ledger/releases/slug-a")
    );
    let body = ready.comment_body();
    assert!(body.contains("Plan: 0 to add, 1 to change, 0 to destroy; 0 to forget, 0 to replace."));
    assert!(body.contains("![Forest pipeline](https://forest.example/github/rollout/v1/"));
    assert!(!body.contains("example.one"));
    assert!(body.len() < 4096);

    a.metadata.insert(PLAN_STATE_KEY.into(), "failed".into());
    a.metadata.insert(
        "forest_pr_plan_failure".into(),
        "Error: no file exists at ./data/policy.json".into(),
    );
    let failed = render_fixture(&target, &a);
    assert_eq!(
        failed.check_state(),
        CheckState::Completed(CheckConclusion::Failure)
    );
    assert!(!failed.comment_body().contains("policy.json"));
    assert!(!failed.check_summary().contains("policy.json"));
}

#[test]
fn the_required_check_only_passes_when_a_plan_is_ready() {
    let destination = destination();
    let route = configured(&destination);
    let target = target(&route, 712);
    let mut proposal = proposed("a", 712, HEAD);
    for (state, failure, expected) in [
        ("pending", "", ("in_progress", None)),
        ("ready", "", ("completed", Some("success"))),
        ("failed", "stale", ("completed", Some("failure"))),
        ("failed", "unavailable", ("completed", Some("failure"))),
        ("failed", "timed_out", ("completed", Some("failure"))),
    ] {
        proposal
            .metadata
            .insert(PLAN_STATE_KEY.into(), state.into());
        proposal
            .metadata
            .insert(PLAN_SUMMARY_KEY.into(), counts("update"));
        proposal
            .metadata
            .insert("forest_pr_plan_failure".into(), failure.into());
        let rendered = render_fixture(&target, &proposal);
        assert_eq!(
            preview_gate_status(rendered.check_state()),
            expected,
            "{state}/{failure}"
        );
    }
}

#[test]
fn pipeline_images_serve_any_configured_destination_but_only_one() {
    let destination = destination();
    let route = configured(&destination);
    let target = target(&route, 712);
    let a = proposed("a", 712, HEAD);
    let body = render_fixture(&target, &a).comment_body().to_owned();
    let image = body
        .split("/github/rollout/v1/")
        .nth(1)
        .and_then(|rest| rest.split(')').next())
        .unwrap();
    let svg = origin().pipeline_svg(image).unwrap();
    assert!(svg.contains(">ledger</text>"));
    assert!(
        ForestOrigin::new("https://forest.example")
            .unwrap()
            .with_configured_pipeline_images(b"another key")
            .pipeline_svg(image)
            .is_none()
    );
    assert!(
        ForestOrigin::new("https://forest.example")
            .unwrap()
            .with_pipeline_images(b"test key", "hubspot")
            .pipeline_svg(image)
            .is_none()
    );
}

#[test]
fn only_outcomes_a_retry_cannot_change_are_skipped() {
    use GitHubAnnotationError::*;
    for error in [PermissionDenied, InvalidResponse, CompletedCheck] {
        assert!(permanent(&error.into()));
    }
    assert!(permanent(
        &Rejected(reqwest::StatusCode::UNPROCESSABLE_ENTITY).into()
    ));
    assert!(permanent(&RenderError::OutputLimit.into()));
    for error in [Transport, AmbiguousWrite, ClientUnavailable] {
        assert!(!permanent(&error.into()));
    }
    assert!(!permanent(
        &Rejected(reqwest::StatusCode::BAD_GATEWAY).into()
    ));
    assert!(!permanent(&anyhow::anyhow!("Forest unavailable")));
}

#[test]
fn only_enabled_unsuspended_installations_are_followed() {
    let github = |org: &str, enabled: bool, suspended: bool| Integration {
        organisation: org.into(),
        integration_type: IntegrationType::GitHub,
        enabled,
        config: IntegrationConfig::GitHub {
            installation_id: 47,
            account_id: 66,
            account_login: "owner".into(),
            installed_by_login: "someone".into(),
            suspended,
        },
        ..sample()
    };
    let followed = github_organisations([
        github("live", true, false),
        github("disabled", false, false),
        github("suspended", true, true),
    ]);
    assert_eq!(followed.into_iter().collect::<Vec<_>>(), ["live"]);
}

fn sample() -> Integration {
    serde_json::from_value(json!({
        "id": "integration", "organisation": "", "integration_type": "github", "name": "GitHub",
        "enabled": true, "created_by": "", "created_at": "2026-12-16T12:00:00Z",
        "updated_at": "2026-12-16T12:00:00Z",
        "config": {"type": "github", "installation_id": 1, "account_id": 1,
            "account_login": "", "installed_by_login": ""}
    }))
    .expect("integration fixture")
}

#[test]
fn a_release_names_its_repository_only_on_the_configured_github_host() {
    let name = |url| repository_name("https://github.com", url);
    for url in [
        "https://github.com/owner/infra-ledger",
        "https://github.com/owner/infra-ledger.git",
        "https://github.com/owner/infra-ledger/",
        "git@github.com:owner/infra-ledger.git",
        "ssh://git@github.com/owner/infra-ledger",
    ] {
        assert_eq!(name(url), Some(("owner", "infra-ledger")), "{url}");
    }
    for url in [
        "https://github.com.evil.example/owner/infra-ledger",
        "https://gitlab.com/owner/infra-ledger",
        "git@github.com.evil.example:owner/infra-ledger.git",
        "https://github.com/owner",
        "https://github.com/owner/infra-ledger/tree/main",
        "https://github.com//infra-ledger",
        "https://github.com/owner/..",
        "https://github.com/../infra-ledger",
        "https://github.com/owner/infra-ledger?other=value",
        "https://github.com/owner/infra-ledger#fragment",
        "https://github.com/owner/%2fother",
        "",
    ] {
        assert_eq!(name(url), None, "{url}");
    }
}

fn pipeline(stages: &[(&str, &str, &str, Option<&str>)]) -> ReleaseIntentState {
    ReleaseIntentState {
        project: "infra-ledger".into(),
        artifact_id: "upload-ci".into(),
        release_intent_id: "intent-7".into(),
        created_at: String::new(),
        stages: stages
            .iter()
            .map(|(id, kind, status, approval)| PipelineRunStageState {
                stage_id: (*id).into(),
                stage_type: (*kind).into(),
                environment: Some("staging".into()),
                status: (*status).into(),
                approval_status: approval.map(Into::into),
                error_message: Some("private diagnostic".into()),
                ..Default::default()
            })
            .collect(),
        steps: Vec::new(),
    }
}

#[test]
fn any_pipeline_reports_its_own_stages_and_never_a_diagnostic() {
    let destination = destination();
    let route = configured(&destination);
    let target = target(&route, 712);
    let merge = CommitSha::parse(MERGE).unwrap();
    let released = annotation("ci", PUSH, MERGE);
    let render = |intent: &ReleaseIntentState| {
        render_released(
            &origin(),
            "tenant",
            &target,
            merge,
            &released,
            std::slice::from_ref(intent),
        )
        .unwrap()
    };

    let rolling = render(&pipeline(&[
        ("deploy-dev", "deploy", "SUCCEEDED", None),
        ("soak", "wait", "RUNNING", None),
        ("deploy-prod", "deploy", "PENDING", None),
    ]))
    .unwrap();
    assert_eq!(rolling.check_title(), "Deploying");
    assert_eq!(rolling.check_state(), CheckState::InProgress);
    assert_eq!(
        rolling.details_url(),
        Some("https://forest.example/orgs/tenant/projects/infra-ledger/releases/slug-ci")
    );
    let body = rolling.comment_body();
    for row in [
        "<code>deploy-dev</code> · <code>staging</code> · Succeeded",
        "<code>soak</code> · <code>staging</code> · Running",
        "<code>deploy-prod</code> · <code>staging</code> · Pending",
        "[View in Forest]",
    ] {
        assert!(body.contains(row), "{row} missing from {body}");
    }
    assert!(!body.contains("private diagnostic"));
    assert!(!body.contains("![Forest pipeline]"));

    for (stages, title, state) in [
        (
            vec![("plan", "plan", "RUNNING", Some("AWAITING_APPROVAL"))],
            "Waiting for approval",
            CheckState::InProgress,
        ),
        (
            vec![
                ("deploy-dev", "deploy", "SUCCEEDED", None),
                ("deploy-prod", "deploy", "SKIPPED", None),
            ],
            "Deployed",
            CheckState::Completed(CheckConclusion::Success),
        ),
        (
            vec![
                ("deploy-dev", "deploy", "FAILED", None),
                ("deploy-prod", "deploy", "CANCELLED", None),
            ],
            "Rollout failed",
            CheckState::Completed(CheckConclusion::Failure),
        ),
        (
            vec![("plan", "plan", "CANCELLED", Some("REJECTED"))],
            "Plan rejected",
            CheckState::Completed(CheckConclusion::Failure),
        ),
        (
            vec![("deploy-dev", "deploy", "SUPERSEDED", None)],
            "Rollout superseded",
            CheckState::Completed(CheckConclusion::Neutral),
        ),
    ] {
        let view = render(&pipeline(&stages)).unwrap();
        assert_eq!((view.check_title(), view.check_state()), (title, state));
    }
    assert!(
        render(&pipeline(&[(
            "plan",
            "plan",
            "RUNNING",
            Some("AWAITING_APPROVAL")
        )]))
        .unwrap()
        .comment_body()
        .contains("[Review in Forest]")
    );

    assert!(render(&pipeline(&[])).is_none());
    let mut other = pipeline(&[("deploy-dev", "deploy", "SUCCEEDED", None)]);
    other.artifact_id = "another-upload".into();
    assert!(render(&other).is_none());

    let mut direct = pipeline(&[]);
    direct.steps = vec![ReleaseStepState {
        release_id: "step".into(),
        stage_id: None,
        destination_name: "ledger".into(),
        environment: "staging".into(),
        status: "RUNNING".into(),
        queued_at: None,
        assigned_at: None,
        started_at: None,
        completed_at: None,
        error_message: Some("private diagnostic".into()),
    }];
    let direct = render(&direct).unwrap();
    assert!(
        direct
            .comment_body()
            .contains("<code>ledger</code> · <code>staging</code> · Running")
    );
}

#[test]
fn arbitrary_stage_names_show_only_the_current_successful_plan() {
    let destination = destination();
    let route = configured(&destination);
    let target = target(&route, 712);
    let mut released = annotation("ci", PUSH, MERGE);
    released
        .metadata
        .insert(PLAN_SUMMARY_KEY.into(), counts("update"));
    released
        .metadata
        .insert(PLAN_STATE_KEY.into(), "release:step".into());
    let mut intent = pipeline(&[
        ("inspect", "plan", "RUNNING", Some("AWAITING_APPROVAL")),
        ("publish", "deploy", "PENDING", None),
    ]);
    intent.stages[0].release_ids.push("step".into());
    intent.steps.push(ReleaseStepState {
        release_id: "step".into(),
        stage_id: Some("inspect".into()),
        destination_name: "ledger".into(),
        environment: "staging".into(),
        status: "SUCCEEDED".into(),
        queued_at: None,
        assigned_at: None,
        started_at: None,
        completed_at: None,
        error_message: None,
    });
    let view = |intent: &ReleaseIntentState| {
        render_released(
            &origin(),
            "tenant",
            &target,
            CommitSha::parse(MERGE).unwrap(),
            &released,
            std::slice::from_ref(intent),
        )
        .unwrap()
        .unwrap()
    };
    let waiting = view(&intent);
    assert_eq!(waiting.check_title(), "Waiting for approval");
    assert!(waiting.comment_body().contains("![Forest pipeline]"));
    assert!(
        waiting
            .comment_body()
            .contains("Plan: 0 to add, 1 to change, 0 to destroy; 0 to forget, 0 to replace.")
    );
    intent.stages[0].release_ids = vec!["retry".into()];
    assert!(!view(&intent).comment_body().contains("1 change"));
}

#[test]
fn a_running_stage_keeps_the_check_open_after_another_failed() {
    use StageStatus::*;
    for (stages, state) in [
        (vec![Failed, Running], MergeState::Applying),
        (
            vec![Failed, WaitingForApproval],
            MergeState::WaitingForApproval,
        ),
        (vec![Failed, Pending], MergeState::Failed),
        (vec![Succeeded, Pending], MergeState::Applying),
        (vec![Cancelled, Succeeded], MergeState::Cancelled),
        (vec![Succeeded, Skipped], MergeState::Succeeded),
    ] {
        assert_eq!(release_state(&stages), state, "{stages:?}");
    }
}

#[test]
fn projects_released_from_one_pull_request_keep_separate_checks_and_comments() {
    let destination = destination();
    let route = configured(&destination);
    let pilot = PrTarget::new(route.repository.clone(), 712, HEAD.into(), GENERATION).unwrap();
    let ledger = target(&route, 712);
    let billing = pilot.clone().for_project("infra-billing").unwrap();
    for other in [&pilot, &billing] {
        assert_ne!(ledger.check_name(), other.check_name());
        assert_ne!(ledger.comment_marker(), other.comment_marker());
        assert!(
            !ledger
                .external_id()
                .starts_with(&format!("{}/attempt", other.external_id()))
        );
        assert!(!other.comment_marker().contains(&ledger.comment_marker()));
        assert!(!ledger.comment_marker().contains(&other.comment_marker()));
    }
    assert!(ledger.external_id().starts_with(&pilot.external_id()));
    assert_eq!(ledger.check_name(), "Forest / infra-ledger PR #712 rollout");
    assert!(pilot.for_project("../escape").is_err());
}

#[test]
fn a_released_commit_gets_one_status_per_environment_without_diagnostics() {
    let mut intent = pipeline(&[
        ("deploy-dev", "deploy", "SUCCEEDED", None),
        ("plan-prod", "plan", "RUNNING", Some("AWAITING_APPROVAL")),
        ("deploy-prod", "deploy", "PENDING", None),
    ]);
    intent.stages[0].environment = Some("dev".into());
    for stage in &mut intent.stages[1..] {
        stage.environment = Some("prod".into());
    }
    let released = annotation("ci", "ci", MERGE);
    let intents = [intent];
    let stages = commit_stages("infra-ledger", &released, &intents).unwrap();
    assert_eq!(
        stages.iter().map(|(env, _)| *env).collect::<Vec<_>>(),
        ["dev", "prod", "prod"]
    );
    let project = ProjectRef {
        organisation: ForestId::new("tenant").unwrap(),
        project: ForestId::new("infra-ledger").unwrap(),
    };
    let check = |environment: &str| {
        let group: Vec<ReleaseStage<'_>> = stages
            .iter()
            .filter(|(env, _)| *env == environment)
            .map(|(_, stage)| *stage)
            .collect();
        let statuses: Vec<StageStatus> = group.iter().map(|s| s.status).collect();
        let check = render_release_check(
            &origin(),
            project,
            ForestId::new(&released.slug).unwrap(),
            release_state(&statuses),
            &group,
        )
        .unwrap();
        let status = commit_status(&check, &statuses);
        (check, status)
    };

    let (dev, status) = check("dev");
    assert_eq!(status, ("completed", Some("success"), "success"));
    assert_eq!(dev.title, "Deployed");
    assert!(dev.summary.contains("<code>deploy-dev</code>") && !dev.summary.contains("prod"));

    let (prod, status) = check("prod");
    assert_eq!(status, ("completed", Some("action_required"), "pending"));
    assert_eq!(prod.title, "Waiting for approval");
    assert!(prod.summary.contains("[Review in Forest]"));
    assert_eq!(
        prod.details_url,
        "https://forest.example/orgs/tenant/projects/infra-ledger/releases/slug-ci"
    );
    assert!(!prod.summary.contains("private diagnostic"));

    let mut rerun = pipeline(&[("deploy-dev", "deploy", "RUNNING", None)]);
    rerun.release_intent_id = "intent-8".into();
    rerun.created_at = "2026-12-16T13:00:00Z".into();
    let mut failed = pipeline(&[("deploy-dev", "deploy", "FAILED", None)]);
    failed.created_at = "2026-12-16T12:00:00Z".into();
    let runs = [failed, rerun];
    let newest = commit_stages("infra-ledger", &released, &runs).unwrap();
    assert_eq!(
        newest.iter().map(|(_, s)| s.status).collect::<Vec<_>>(),
        [StageStatus::Running]
    );
}

#[test]
fn a_successful_merge_check_explains_its_policy_approval() {
    let released = annotation("ci", PUSH, MERGE);
    let mut run = pipeline(&[
        ("plan-staging", "plan", "SUCCEEDED", Some("APPROVED")),
        ("deploy-staging", "deploy", "SUCCEEDED", None),
    ]);
    let reason = "auto-approved by policy: GitHub merge";
    run.stages[0].approval_reason = Some(reason.into());
    let runs = [run];
    let stages = commit_stages("infra-ledger", &released, &runs).unwrap();
    let stages: Vec<_> = stages.into_iter().map(|(_, stage)| stage).collect();
    let check = render_release_check(
        &origin(),
        ProjectRef {
            organisation: ForestId::new("tenant").unwrap(),
            project: ForestId::new("infra-ledger").unwrap(),
        },
        ForestId::new("ci").unwrap(),
        MergeState::Succeeded,
        &stages,
    )
    .unwrap();
    let summary = check.summary.replace("&#x3a;", ":").replace("&#x2f;", "/");
    assert!(summary.contains(reason), "{summary}");
    assert!(!check.summary.contains("private diagnostic"));
}

#[test]
fn a_commit_status_follows_the_release_from_queued_to_its_outcome() {
    use StageStatus::*;
    let status = |stages: &[StageStatus]| {
        let project = ProjectRef {
            organisation: ForestId::new("tenant").unwrap(),
            project: ForestId::new("infra-ledger").unwrap(),
        };
        let check = render_release_check(
            &origin(),
            project,
            ForestId::new("slug").unwrap(),
            release_state(stages),
            &[],
        )
        .unwrap();
        commit_status(&check, stages)
    };
    assert_eq!(status(&[Pending, Pending]), ("queued", None, "queued"));
    assert_eq!(
        status(&[Succeeded, Running]),
        ("in_progress", None, "in_progress")
    );
    assert_eq!(
        status(&[Succeeded, Pending]),
        ("in_progress", None, "in_progress")
    );
    assert_eq!(
        status(&[Succeeded, Failed]),
        ("completed", Some("failure"), "failure")
    );
    assert_eq!(
        status(&[Rejected, Cancelled]),
        ("completed", Some("failure"), "failure")
    );
    assert_eq!(
        status(&[Superseded]),
        ("completed", Some("neutral"), "inactive")
    );
}

#[test]
fn a_superseded_check_names_the_release_that_carries_its_change_and_no_diagnostic() {
    let reason = "superseded by release brave-otter (2f10cc2), which contains this commit and plans ledger after it";
    let mut retired = pipeline(&[
        ("plan", "plan", "SUPERSEDED", None),
        ("deploy", "deploy", "SUPERSEDED", None),
    ]);
    retired.stages[0].error_message = Some(reason.into());
    retired.stages[1].error_message = Some("upstream stage superseded".into());
    assert_eq!(superseded_reason(&retired), Some(reason));
    assert_eq!(
        phase_status(Phase::Deploy, StageStatus::Superseded),
        ("Superseded", "completed", Some("neutral"))
    );

    let diagnostic = pipeline(&[("plan", "plan", "SUPERSEDED", None)]);
    assert_eq!(superseded_reason(&diagnostic), None);
}

#[test]
fn a_released_commit_gets_a_plan_and_a_deploy_check_per_destination() {
    let step = |id: &str, stage: &str, destination: &str, status: &str| ReleaseStepState {
        release_id: id.into(),
        stage_id: Some(stage.into()),
        destination_name: destination.into(),
        environment: "staging".into(),
        status: status.into(),
        queued_at: None,
        assigned_at: None,
        started_at: None,
        completed_at: None,
        error_message: None,
    };
    let released = annotation("ci", PUSH, MERGE);
    let checks = |intent: ReleaseIntentState| {
        let runs = [intent];
        phase_checks("infra-ledger", &released, &runs)
            .into_iter()
            .map(|c| (c.destination.to_owned(), c.phase, c.status))
            .collect::<Vec<_>>()
    };
    use Phase::*;
    use StageStatus::*;

    let mut planning = pipeline(&[
        ("plan", "plan", "RUNNING", None),
        ("deploy", "deploy", "PENDING", None),
    ]);
    planning.steps = vec![
        step("a", "plan", "ledger-a", "RUNNING"),
        step("b", "plan", "ledger-b", "SUCCEEDED"),
    ];
    assert_eq!(
        checks(planning),
        [
            ("ledger-a".into(), Plan, Running),
            ("ledger-b".into(), Plan, Succeeded),
            ("ledger-a".into(), Deploy, Pending),
            ("ledger-b".into(), Deploy, Pending),
        ]
    );

    let mut waiting = pipeline(&[
        ("plan", "plan", "RUNNING", Some("AWAITING_APPROVAL")),
        ("wait", "wait", "PENDING", None),
        ("deploy", "deploy", "PENDING", None),
    ]);
    waiting.steps = vec![step("a", "plan", "ledger-a", "SUCCEEDED")];
    assert_eq!(
        checks(waiting),
        [
            ("ledger-a".into(), Plan, WaitingForApproval),
            ("ledger-a".into(), Deploy, Pending),
        ]
    );

    let mut retired = pipeline(&[
        ("plan", "plan", "SUPERSEDED", None),
        ("deploy", "deploy", "RUNNING", None),
    ]);
    retired.steps = vec![
        step("a", "plan", "ledger-a", "SUCCEEDED"),
        step("b", "deploy", "ledger-a", "QUEUED"),
    ];
    assert_eq!(
        checks(retired),
        [
            ("ledger-a".into(), Plan, Superseded),
            ("ledger-a".into(), Deploy, Running),
        ]
    );

    let mut direct = pipeline(&[]);
    direct.steps = vec![ReleaseStepState {
        stage_id: None,
        ..step("a", "", "ledger-a", "FAILED")
    }];
    assert_eq!(checks(direct), [("ledger-a".into(), Deploy, Failed)]);

    assert_eq!(phase_status(Plan, Pending), ("Plan queued", "queued", None));
    assert_eq!(
        phase_status(Plan, Running),
        ("Planning", "in_progress", None)
    );
    assert_eq!(
        phase_status(Deploy, Succeeded),
        ("Deployed", "completed", Some("success"))
    );
    assert_eq!(
        phase_status(Plan, WaitingForApproval).2,
        Some("action_required")
    );
}
