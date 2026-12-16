use super::*;
use forage_core::integrations::github_pr::{CheckConclusion, CheckState};
use forage_core::platform::ReleaseStepState;

fn artifact() -> Artifact {
    Artifact {
        id: "annotation".into(),
        artifact_id: "artifact".into(),
        slug: "real-release".into(),
        project: Some(forage_grpc::Project {
            organisation: "org".into(),
            project: PROJECT.into(),
            ..Default::default()
        }),
        r#ref: Some(forage_grpc::Ref {
            branch: Some("main".into()),
            commit_sha: "b".repeat(40),
            ..Default::default()
        }),
        ..Default::default()
    }
}

fn intent(approval: &str, deploy: &str) -> ReleaseIntentState {
    ReleaseIntentState {
        project: PROJECT.into(),
        artifact_id: "artifact".into(),
        release_intent_id: "exact-intent".into(),
        created_at: String::new(),
        stages: vec![
            PipelineRunStageState {
                stage_id: PLAN_STAGE.into(),
                stage_type: "plan".into(),
                environment: Some(ENVIRONMENT.into()),
                auto_approve: Some(false),
                release_ids: vec!["plan-step".into()],
                approval_status: Some(approval.into()),
                status: if approval == "APPROVED" {
                    "SUCCEEDED"
                } else {
                    "RUNNING"
                }
                .into(),
                ..Default::default()
            },
            PipelineRunStageState {
                stage_id: DEPLOY_STAGE.into(),
                stage_type: "deploy".into(),
                environment: Some(ENVIRONMENT.into()),
                depends_on: vec![PLAN_STAGE.into()],
                status: deploy.into(),
                release_ids: vec!["deploy-step".into()],
                ..Default::default()
            },
        ],
        steps: vec![
            ReleaseStepState {
                release_id: "deploy-step".into(),
                stage_id: Some(DEPLOY_STAGE.into()),
                destination_name: DESTINATION.into(),
                environment: ENVIRONMENT.into(),
                status: deploy.into(),
                queued_at: None,
                assigned_at: None,
                started_at: None,
                completed_at: None,
                error_message: Some("private diagnostic".into()),
            },
            ReleaseStepState {
                release_id: "plan-step".into(),
                stage_id: Some(PLAN_STAGE.into()),
                destination_name: DESTINATION.into(),
                environment: ENVIRONMENT.into(),
                status: "SUCCEEDED".into(),
                queued_at: None,
                assigned_at: None,
                started_at: None,
                completed_at: None,
                error_message: None,
            },
        ],
    }
}

#[test]
fn exact_merge_only_and_no_arbitrary_attempt_on_ambiguity() {
    let merge = CommitSha::parse(&"b".repeat(40)).unwrap();
    let a = artifact();
    assert!(merge_annotation(&PILOT, "org", merge, std::slice::from_ref(&a)).is_some());
    assert!(merge_annotation(&PILOT, "other", merge, std::slice::from_ref(&a)).is_none());
    assert!(
        merge_annotation(
            &PILOT,
            "org",
            CommitSha::parse(&"a".repeat(40)).unwrap(),
            std::slice::from_ref(&a)
        )
        .is_none()
    );
    let mut preview = a.clone();
    preview.source = Some(forage_grpc::Source {
        source_type: Some("github_pr_preview".into()),
        ..Default::default()
    });
    assert!(merge_annotation(&PILOT, "org", merge, &[preview]).is_none());
    assert!(merge_annotation(&PILOT, "org", merge, &[a.clone(), a.clone()]).is_none());
    let mut other = intent("APPROVED", "SUCCEEDED");
    other.artifact_id = "other".into();
    assert!(release_status(&PILOT, &a, &[other]).is_none());
    let i = intent("APPROVED", "SUCCEEDED");
    assert!(release_status(&PILOT, &a, &[i.clone(), i]).is_none());
}

#[test]
fn ambiguous_retry_repairs_only_the_original_completed_projection() {
    let a = artifact();
    let target = PrTarget::new(
        RepositoryTarget::new(1, 2, "org".into(), PROJECT.into()).unwrap(),
        59,
        "a".repeat(40),
        PREVIEW_GENERATION,
    )
    .unwrap();
    let merge = CommitSha::parse(&"b".repeat(40)).unwrap();
    let origin = ForestOrigin::new("https://forest.example").unwrap();
    let i = intent("APPROVED", "SUCCEEDED");
    let mut later = intent("APPROVED", "FAILED");
    later.release_intent_id = "other".into();
    let sealed = render_merge(
        &PILOT,
        &target,
        &origin,
        "org",
        merge,
        attempt(&PILOT, &a, &i).as_ref(),
        None,
    )
    .unwrap();
    let repair = |summary| {
        sealed_view(
            &PILOT,
            &target,
            &origin,
            "org",
            merge,
            std::slice::from_ref(&a),
            &[later.clone(), i.clone()],
            summary,
            None,
        )
        .unwrap()
    };
    assert_eq!(
        repair(sealed.check_summary()).unwrap().comment_body(),
        sealed.comment_body()
    );
    assert!(repair("arbitrary text").is_none());
}

#[test]
fn no_green_from_a_plan_or_another_destination() {
    let mut i = intent("APPROVED", "SUCCEEDED");
    i.steps[0].stage_id = Some(PLAN_STAGE.into());
    assert!(release_status(&PILOT, &artifact(), std::slice::from_ref(&i)).is_none());
    i.steps[0].stage_id = Some(DEPLOY_STAGE.into());
    i.steps[0].destination_name = "other".into();
    assert!(release_status(&PILOT, &artifact(), std::slice::from_ref(&i)).is_none());
    i.stages.pop();
    assert!(release_status(&PILOT, &artifact(), &[i]).is_none());
}

#[test]
fn queued_deploy_is_not_running_and_an_unrelated_diagnostic_is_not_staleness() {
    let a = artifact();
    let mut i = intent("APPROVED", "RUNNING");
    i.steps[0].status = "QUEUED".into();
    assert_eq!(
        release_status(&PILOT, &a, std::slice::from_ref(&i))
            .unwrap()
            .state,
        MergeState::Approved
    );
    i.steps[0].destination_name = "other".into();
    assert!(release_status(&PILOT, &a, &[i]).is_none());
    let mut i = intent("AWAITING_APPROVAL", "PENDING");
    i.stages[1].release_ids.clear();
    i.steps.remove(0);
    i.stages[0].error_message = Some("unrelated diagnostic".into());
    assert_eq!(
        release_status(&PILOT, &a, std::slice::from_ref(&i))
            .unwrap()
            .state,
        MergeState::WaitingForApproval
    );
    i.steps[0].destination_name = "other".into();
    assert!(release_status(&PILOT, &a, &[i]).is_none());
}

#[test]
fn release_wakes_repair_the_old_filter_but_cannot_enable_planning() {
    let scope = parse_scope(r#"{"organisation":"org","installation_id":13,"repository_id":93,"owner":"org","repository":"demo","pull_request":59}"#).unwrap();
    let mut subscription = forage_grpc::EventSubscription {
        status: "active".into(),
        resource_types: vec!["github_pr_observation".into()],
        ..Default::default()
    };
    assert!(!SUBSCRIPTION.is_ours(&subscription));
    subscription.resource_types = ["approval", "github_pr_observation", "pipeline", "release"]
        .map(String::from)
        .into();
    assert!(SUBSCRIPTION.is_ours(&subscription));
    for kind in ["release", "approval", "pipeline"] {
        let mut event = forage_grpc::OrgEvent {
            organisation: "org".into(),
            project: PROJECT.into(),
            resource_type: kind.into(),
            ..Default::default()
        };
        assert!(scope.wants_release(&event) && !scope.wants_event(&event));
        event.project = "other".into();
        assert!(!scope.wants_release(&event));
    }
}

#[test]
fn a_cancelled_step_does_not_seal_the_check_before_the_stage_fails() {
    let a = artifact();
    let mut i = intent("APPROVED", "RUNNING");
    i.steps[0].status = "CANCELLED".into();
    assert_eq!(
        release_status(&PILOT, &a, std::slice::from_ref(&i))
            .unwrap()
            .state,
        MergeState::Finalizing
    );
    i.stages[1].status = "FAILED".into();
    assert_eq!(
        release_status(&PILOT, &a, &[i]).unwrap().state,
        MergeState::Failed
    );
}

#[test]
fn same_head_check_and_comment_follow_authoritative_release_only() {
    use CheckConclusion::*;
    use CheckState::*;
    let target = PrTarget::new(
        RepositoryTarget::new(1, 2, "org".into(), PROJECT.into()).unwrap(),
        59,
        "a".repeat(40),
        PREVIEW_GENERATION,
    )
    .unwrap();
    let merge = CommitSha::parse(&"b".repeat(40)).unwrap();
    let origin = ForestOrigin::new("https://forest.example")
        .unwrap()
        .with_pipeline_images(b"test key", DESTINATION);
    let mut versions = std::collections::HashSet::new();
    let mut a = artifact();
    let mut preview = artifact();
    preview.slug = "speculative".into();
    for (annotation, state, action, name) in [
        (&mut a, "release:plan-step", "update", "actual"),
        (&mut preview, "ready", "delete", "proposed"),
    ] {
        let json = serde_json::json!({"format_version":"1.2","configuration":{},"planned_values":{},
            "resource_changes":[{"address":format!("example.{name}"),"type":"example","name":name,"change":{"actions":[action]}}]});
        let summary =
            forest_plan_summary::summarize_plan(&json, &[1; 32], &Default::default()).unwrap();
        let symbol = if action == "update" { "~" } else { "-" };
        let text = format!(
            "OpenTofu will perform the following actions:\n\n  # example.{name} will change\n  {symbol} resource \"example\" \"{name}\" {{\n      {symbol} label = \"before\" -> \"after\"\n    }}\n\nPlan: 1 action.\n"
        );
        let diff = PreviewDiff::from_masked_plan(&text, &json, |_| {});
        annotation.metadata = HashMap::from([
            (PLAN_STATE_KEY.into(), state.into()),
            (
                PLAN_SUMMARY_KEY.into(),
                serde_json::to_string(&summary).unwrap(),
            ),
            (PLAN_DIFF_KEY.into(), serde_json::to_string(&diff).unwrap()),
        ]);
    }
    let waiting =
        render_merge(&PILOT, &target, &origin, "org", merge, None, Some(&preview)).unwrap();
    assert!(waiting.comment_body().contains("Last PR preview"));
    assert!(waiting.comment_body().contains("proposed"));
    for (approval, deploy, title, outcome) in [
        (
            "AWAITING_APPROVAL",
            "PENDING",
            "Waiting for approval",
            InProgress,
        ),
        ("APPROVED", "PENDING", "Approved", InProgress),
        ("APPROVED", "RUNNING", "Deploying", InProgress),
        ("APPROVED", "SUCCEEDED", "Deployed", Completed(Success)),
        ("APPROVED", "FAILED", "Rollout failed", Completed(Failure)),
        (
            "AWAITING_APPROVAL",
            "FAILED",
            "Rollout failed",
            Completed(Failure),
        ),
        ("REJECTED", "CANCELLED", "Plan rejected", Completed(Failure)),
        (
            "APPROVED",
            "SUPERSEDED",
            "Rollout superseded",
            Completed(Cancelled),
        ),
    ] {
        let release = release_status(&PILOT, &a, &[intent(approval, deploy)]).unwrap();
        let view = render_merge(
            &PILOT,
            &target,
            &origin,
            "org",
            merge,
            Some(&release),
            Some(&preview),
        )
        .unwrap();
        assert_eq!(view.check_state(), outcome);
        assert_eq!(view.check_title(), title);
        assert_eq!(
            view.details_url(),
            Some(
                "https://forest.example/orgs/org/projects/infrastructure-hubspot/releases/real-release"
            )
        );
        assert!(view.comment_body().starts_with(&target.comment_marker()));
        let image = view
            .comment_body()
            .lines()
            .nth(1)
            .unwrap()
            .strip_prefix("![Forest pipeline](https://forest.example/github/rollout/v1/")
            .unwrap()
            .strip_suffix(')')
            .unwrap();
        assert!(versions.insert(image.to_owned()));
        let svg = origin.pipeline_svg(image).unwrap();
        assert!(svg.contains("+0  ~1  −0") && svg.contains(">hubspot</text>"));
        assert!(svg.contains("Plan: complete"));
        if approval == "AWAITING_APPROVAL" && deploy == "FAILED" {
            assert!(svg.contains("Approval: pending"));
        }
        assert!(svg.contains(match title {
            "Waiting for approval" => "Approval: waiting",
            "Approved" => "Deploy: pending",
            "Deploying" => "Deploy: running",
            "Deployed" => "Deploy: complete",
            "Rollout failed" => "Deploy: failed",
            "Plan rejected" => "Approval: failed",
            "Rollout superseded" => "Deploy: stopped",
            _ => unreachable!(),
        }));
        for private in [
            "exact-intent",
            "actual",
            "proposed",
            "before",
            "after",
            "real-release",
        ] {
            assert!(!svg.contains(private));
        }
        let sealed =
            render_merge(&PILOT, &target, &origin, "org", merge, Some(&release), None).unwrap();
        assert_eq!(view.check_summary(), sealed.check_summary());
        assert!(!sealed.comment_body().contains("proposed"));
        let (_, old) = view.comment_body().split_once("Last PR preview").unwrap();
        assert!(old.contains("**1 destroy**") && old.contains("\"proposed\""));
        for output in [view.comment_body(), view.check_summary()] {
            assert!(output.contains("https://forest.example/orgs/org/projects/infrastructure-hubspot/releases/real-release"));
            assert!(output.contains(merge.as_str()) && output.contains(target.head_sha()));
            assert!(output.contains("exact-intent") && !output.contains("private diagnostic"));
            let current = output
                .split("<details>\n<summary>Last PR preview")
                .next()
                .unwrap()
                .split("<details>\n<summary>Debug")
                .next()
                .unwrap();
            assert!(current.contains("1 change") && current.contains("\"actual\""));
            assert!(current.contains("\"before\" -&gt; \"after\""));
            assert!(!current.contains("proposed") && !current.contains("exact-intent"));
            assert_eq!(
                current.matches("[View in Forest](").count()
                    + current.matches("[Review in Forest](").count(),
                1
            );
            for noise in ["none listed", "Pending.", "## Result"] {
                assert!(!output.contains(noise));
            }
        }
    }
    a.metadata
        .insert(PLAN_STATE_KEY.into(), "release:other-step".into());
    let other = release_status(&PILOT, &a, &[intent("APPROVED", "SUCCEEDED")]).unwrap();
    let view = render_merge(
        &PILOT,
        &target,
        &origin,
        "org",
        merge,
        Some(&other),
        Some(&preview),
    )
    .unwrap();
    assert!(view.check_summary().contains("Plan unavailable"));
    assert!(!view.check_summary().contains("\"actual\""));
    assert!(view.comment_body().contains("\"proposed\""));
    let mut stale = intent("AWAITING_APPROVAL", "PENDING");
    stale.stages[0].error_message = Some("stale: private".into());
    assert_eq!(
        release_status(&PILOT, &a, &[stale]).unwrap().state,
        MergeState::Stale
    );
}
