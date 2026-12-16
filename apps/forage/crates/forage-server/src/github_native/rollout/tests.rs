use forage_core::integrations::github_pr::{CheckConclusion, CheckState};
use forage_core::integrations::{Integration, IntegrationType};
use forage_core::platform::{PipelineRunStageState, ReleaseStepState};
use forage_grpc::{Destination, DestinationType, Project, Ref, Source};
use serde_json::json;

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
                    "repository_id":87,"installation_id":47,"branch":"main"})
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
            ..Default::default()
        }),
        metadata: [
            ("forest_native_destination", "ledger"),
            ("forest_native_repository_id", "87"),
            ("forest_native_installation_id", "47"),
        ]
        .map(|(k, v)| (k.into(), v.into()))
        .into(),
        ..Default::default()
    }
}

fn proposed(id: &str, number: u64, head: &str) -> Artifact {
    let mut a = annotation(id, PREVIEW, MERGE);
    a.metadata.extend(
        [
            (MARKER_KEY, "native".to_owned()),
            (TARGET_BRANCH_KEY, "main".into()),
            (BASE_KEY, BASE.into()),
            (HEAD_KEY, head.into()),
            (NUMBER_KEY, number.to_string()),
            (INSTALLATION_KEY, "47".into()),
            (REPOSITORY_KEY, "87".into()),
        ]
        .map(|(k, v)| (k.to_owned(), v)),
    );
    a
}

fn target(route: &Route<'_>, number: u64) -> PrTarget {
    PrTarget::new(route.repository.clone(), number, HEAD.into(), GENERATION)
        .unwrap()
        .for_project(route.project_name())
        .unwrap()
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
    let plan = [("head_sha", HEAD), ("destination", "ledger")];
    assert_eq!(
        wake(&event(
            "github_pr_observation",
            "preview_plan_updated",
            "712",
            &plan
        )),
        Some(Wake::Preview {
            number: 712,
            head: HEAD,
            destination: "ledger"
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
    let destination = destination();
    let route = Route::configured(&destination, "tenant").unwrap();
    let ours = proposed("a", 712, HEAD);
    let found = proposal(&route, &ours).unwrap();
    assert_eq!((found.number, found.head), (712, HEAD));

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
        altered(DESTINATION, Some("other")),
        altered(TARGET_BRANCH_KEY, Some("release")),
        altered(REPOSITORY_KEY, Some("88")),
        altered(INSTALLATION_KEY, Some("48")),
        altered(NUMBER_KEY, Some("0")),
        altered(HEAD_KEY, None),
        Artifact {
            source: Some(Source {
                source_type: Some("cli".into()),
                ..Default::default()
            }),
            ..ours.clone()
        },
    ] {
        assert!(proposal(&route, &other).is_none());
    }
    assert!(!is_push(&route, &ours));

    let pushed = annotation("p", PUSH, MERGE);
    assert!(is_push(&route, &pushed));
    assert!(proposal(&route, &pushed).is_none());
    let mut foreign = pushed.clone();
    foreign
        .metadata
        .insert("forest_native_repository_id".into(), "88".into());
    assert!(!is_push(&route, &foreign));
    assert!(!is_push(&route, &annotation("c", "cli", MERGE)));
}

#[test]
fn a_late_result_for_an_older_head_cannot_replace_the_newest_proposal() {
    let destination = destination();
    let route = Route::configured(&destination, "tenant").unwrap();
    let newest_first = [
        proposed("other-pr", 713, HEAD),
        proposed("new", 712, HEAD),
        proposed("old", 712, BASE),
    ];
    let newest = newest_proposal(&route, &newest_first, 712).unwrap();
    assert_eq!((newest.annotation.id.as_str(), newest.head), ("new", HEAD));
    assert!(newest_proposal(&route, &newest_first, 714).is_none());
}

#[test]
fn a_proposal_publishes_counts_and_its_own_run_without_plan_text() {
    let destination = destination();
    let route = Route::configured(&destination, "tenant").unwrap();
    let target = target(&route, 712);
    let mut a = proposed("a", 712, HEAD);

    let pending = render_proposal(&origin(), &route, &target, &a).unwrap();
    assert_eq!(pending.check_state(), CheckState::InProgress);
    assert_eq!(pending.check_title(), "Preview pending");

    a.metadata.insert(PLAN_STATE_KEY.into(), "ready".into());
    a.metadata.insert(PLAN_SUMMARY_KEY.into(), counts("update"));
    let ready = render_proposal(&origin(), &route, &target, &a).unwrap();
    assert_eq!(
        ready.check_state(),
        CheckState::Completed(CheckConclusion::Success)
    );
    assert_eq!(
        ready.details_url(),
        Some("https://forest.example/orgs/tenant/projects/infra-ledger/releases/slug-a")
    );
    let body = ready.comment_body();
    assert!(body.contains("0 add · 1 change · 0 destroy"));
    assert!(body.contains("![Forest pipeline](https://forest.example/github/rollout/v1/"));
    assert!(!body.contains("details unavailable"));
    assert!(body.contains("Pipeline: <code>ledger</code>"));
    assert!(!body.contains("No trigger matches"));
    assert!(!body.contains("example.one"));
    assert!(body.len() < 4096);

    a.metadata.insert(PLAN_STATE_KEY.into(), "failed".into());
    a.metadata.insert(
        "forest_pr_plan_failure".into(),
        "Error: no file exists at ./data/policy.json".into(),
    );
    let failed = render_proposal(&origin(), &route, &target, &a).unwrap();
    assert_eq!(
        failed.check_state(),
        CheckState::Completed(CheckConclusion::Failure)
    );
    assert!(!failed.comment_body().contains("policy.json"));
    assert!(!failed.check_summary().contains("policy.json"));

    a.metadata.remove(BASE_KEY);
    assert!(render_proposal(&origin(), &route, &target, &a).is_err());
}

#[test]
fn a_merged_release_is_read_against_the_configured_destination() {
    let destination = destination();
    let route = Route::configured(&destination, "tenant").unwrap();
    let names = Names::new(&route);
    let lane = names.lane(&route);
    let merge = CommitSha::parse(MERGE).unwrap();
    let target = target(&route, 712);
    let mut preview = proposed("preview", 712, HEAD);
    preview
        .metadata
        .insert(PLAN_STATE_KEY.into(), "ready".into());
    preview
        .metadata
        .insert(PLAN_SUMMARY_KEY.into(), counts("update"));
    let mut pushed = annotation("push", PUSH, MERGE);
    pushed
        .metadata
        .insert(PLAN_STATE_KEY.into(), "release:plan-step".into());
    pushed
        .metadata
        .insert(PLAN_SUMMARY_KEY.into(), counts("create"));
    let annotations = [pushed, preview];

    let stage = |id: &str, kind: &str, status: &str| PipelineRunStageState {
        stage_id: id.into(),
        stage_type: kind.into(),
        environment: Some("staging".into()),
        status: status.into(),
        ..Default::default()
    };
    let step = |id: &str, stage: &str| ReleaseStepState {
        release_id: id.into(),
        stage_id: Some(stage.into()),
        destination_name: "ledger".into(),
        environment: "staging".into(),
        status: "SUCCEEDED".into(),
        queued_at: None,
        assigned_at: None,
        started_at: None,
        completed_at: None,
        error_message: None,
    };
    let intent = ReleaseIntentState {
        project: "infra-ledger".into(),
        artifact_id: "upload-push".into(),
        release_intent_id: "intent-1".into(),
        created_at: String::new(),
        stages: vec![
            PipelineRunStageState {
                auto_approve: Some(false),
                release_ids: vec!["plan-step".into()],
                approval_status: Some("AWAITING_APPROVAL".into()),
                ..stage("plan-ledger", "plan", "RUNNING")
            },
            PipelineRunStageState {
                depends_on: vec!["plan-ledger".into()],
                ..stage("deploy-ledger", "deploy", "PENDING")
            },
        ],
        steps: vec![step("plan-step", "plan-ledger")],
    };

    let release = merge_annotation(&lane, "tenant", merge, &annotations)
        .and_then(|a| release_status(&lane, a, std::slice::from_ref(&intent)))
        .unwrap();
    let view = render_merge(
        &lane,
        &target,
        &origin(),
        "tenant",
        merge,
        Some(&release),
        Some(&annotations[1]),
    )
    .unwrap();
    assert_eq!(view.check_title(), "Waiting for approval");
    let body = view.comment_body();
    assert!(body.contains("1 add · 0 change · 0 destroy"));
    assert!(body.contains("Last PR preview"));
    assert!(body.contains("/projects/infra-ledger/releases/slug-push"));
    assert!(body.contains("![Forest pipeline]("));

    let hubspot = Lane {
        plan_stage: "plan-hubspot",
        ..lane
    };
    assert!(release_status(&hubspot, &annotations[0], &[intent]).is_none());
    assert!(merge_annotation(&lane, "other", merge, &annotations).is_none());
}

#[test]
fn pipeline_images_serve_any_configured_destination_but_only_one() {
    let destination = destination();
    let route = Route::configured(&destination, "tenant").unwrap();
    let target = target(&route, 712);
    let a = proposed("a", 712, HEAD);
    let body = render_proposal(&origin(), &route, &target, &a)
        .unwrap()
        .comment_body()
        .to_owned();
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
            .with_pipeline_images(b"test key", "another")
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
    let route = Route::configured(&destination, "tenant").unwrap();
    let target = target(&route, 712);
    let merge = CommitSha::parse(MERGE).unwrap();
    let released = annotation("ci", "ci", MERGE);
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
            CheckState::Completed(CheckConclusion::Cancelled),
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
    let route = Route::configured(&destination, "tenant").unwrap();
    let shared = PrTarget::new(route.repository.clone(), 712, HEAD.into(), GENERATION).unwrap();
    let ledger = shared.clone().for_project("infra-ledger").unwrap();
    let billing = shared.clone().for_project("infra-billing").unwrap();
    for other in [&shared, &billing] {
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
    assert!(ledger.external_id().starts_with(&shared.external_id()));
    assert_eq!(ledger.check_name(), "Forest / infra-ledger PR #712 rollout");
    assert!(shared.for_project("../escape").is_err());
}
