use std::collections::BTreeMap;

use serde_json::json;

use forest_plan_summary::summarize_plan;

use super::*;

const SHA: &str = "abcdef0123456789abcdef0123456789abcdef01";

fn target() -> PrTarget {
    PrTarget::new(
        RepositoryTarget::new(1, 2, "Forest".into(), "example.repo".into()).unwrap(),
        3,
        SHA.to_ascii_uppercase(),
        4,
    )
    .unwrap()
}

#[test]
fn validation_only_reports_the_revision_without_claiming_a_plan_or_rollout() {
    let target = target();
    let original = render(
        &target,
        &AnnotationView::ValidationOnly(ValidationStatus::Success),
    )
    .unwrap();
    for (status, notice) in [
        (ValidationStatus::Pending, "No unambiguous"),
        (ValidationStatus::Success, "validation passed"),
        (ValidationStatus::Failure, "validation failed"),
    ] {
        let rendered = render(&target, &AnnotationView::ValidationOnly(status)).unwrap();
        assert_eq!(
            rendered.check_state(),
            CheckState::Completed(CheckConclusion::Neutral)
        );
        assert_eq!(
            rendered.check_summary(),
            original.check_summary(),
            "same-head reruns never strand a stale Forest success/failure"
        );
        assert!(rendered.comment_body().contains(notice));
        assert_eq!(rendered.check_name(), "Forest preview — Validation only");
        assert!(
            rendered
                .comment_body()
                .starts_with(&target.comment_marker()),
            "validation preserves the sticky comment identity"
        );
        for body in [rendered.check_summary(), rendered.comment_body()] {
            assert!(body.contains("no Forest plan run"));
            assert!(body.contains(target.head_sha()));
            for claim in ["Apply", "Route", "Approval", "View in Forest", "rollout"] {
                assert!(!body.contains(claim), "{claim} leaked into validation");
            }
        }
    }
}

fn label(text: &str) -> Label<'_> {
    Label::new(text).unwrap()
}

fn id(text: &str) -> ForestId<'_> {
    ForestId::new(text).unwrap()
}

fn project() -> ProjectRef<'static> {
    ProjectRef {
        organisation: id("example"),
        project: id("infra"),
    }
}

fn scope() -> Scope<'static> {
    Scope {
        project: project(),
        environment: label("production"),
        destination: label("cluster"),
        root: Some(label("root-a")),
    }
}

fn render_trusted<'a>(
    route: RouteComparison<'a>,
    rollout: Rollout<'a>,
) -> RenderedAnnotation<'static> {
    static TARGET: std::sync::LazyLock<PrTarget> = std::sync::LazyLock::new(target);
    render(
        &TARGET,
        &AnnotationView::Trusted {
            origin: &ForestOrigin::new("https://forest.example:8443/").unwrap(),
            project: project(),
            route: Some(route),
            rollout,
        },
    )
    .unwrap()
}

fn route<'a>(candidate: RouteSnapshot<'a>) -> RouteComparison<'a> {
    RouteComparison {
        target_branch: label("main"),
        base_sha: CommitSha::parse(SHA).unwrap(),
        resolved_at: chrono::DateTime::from_timestamp(0, 0).unwrap(),
        before: RouteSnapshot::NoMatch,
        candidate,
        registered: None,
    }
}

#[test]
fn invalid_path_segments_and_lifecycle_ids_never_form_github_targets() {
    for bad in [
        "",
        ".",
        "..",
        "a/b",
        "a\\b",
        "a%2fb",
        "a?b",
        "a#b",
        "a\nb",
        "é",
        &"a".repeat(101),
    ] {
        assert!(
            RepositoryTarget::new(1, 2, bad.into(), "ok".into()).is_err(),
            "{bad:?}"
        );
        assert!(
            RepositoryTarget::new(1, 2, "ok".into(), bad.into()).is_err(),
            "{bad:?}"
        );
    }
    let t = target();
    assert!(RepositoryTarget::new(0, 2, "ok".into(), "ok".into()).is_err());
    assert!(RepositoryTarget::new(1, 0, "ok".into(), "ok".into()).is_err());
    for (number, sha, generation) in [
        (0, SHA, 4),
        (3, SHA, 0),
        (3, "abcd", 4),
        (3, "gbcdef0123456789abcdef0123456789abcdef01", 4),
    ] {
        assert!(PrTarget::new(t.repository().clone(), number, sha.into(), generation).is_err());
    }
}

#[test]
fn sticky_comment_identity_survives_head_and_generation_changes_but_check_identity_does_not() {
    let t = target();
    let next_head = PrTarget::new(t.repository().clone(), 3, "0".repeat(40), 4).unwrap();
    let next_generation = PrTarget::new(t.repository().clone(), 3, SHA.into(), 5).unwrap();
    let other_pr = PrTarget::new(t.repository().clone(), 9, SHA.into(), 4).unwrap();
    assert_eq!(t.head_sha(), SHA);
    assert_eq!(t.check_name(), "Forest / PR #3 rollout");
    assert_eq!(t.comment_marker(), "<!-- forest:pr-annotation:v1:1:2:3 -->");
    assert_eq!(
        t.external_id(),
        format!("forest/pr-annotation/v1/1/2/3/{SHA}/4")
    );
    let rendered = render(&t, &AnnotationView::Untrusted).unwrap();
    assert_eq!(rendered.target(), &t);
    for next in [next_head, next_generation] {
        assert_ne!(rendered.target(), &next);
        assert_eq!(t.comment_marker(), next.comment_marker());
        assert_ne!(t.external_id(), next.external_id());
    }
    assert_ne!(t.check_name(), other_pr.check_name());
    assert_ne!(t.comment_marker(), other_pr.comment_marker());
}

#[test]
fn untrusted_view_has_one_sticky_marker_but_no_forest_details_or_plan_counts() {
    let t = target();
    let result = render(&t, &AnnotationView::Untrusted).unwrap();
    assert_eq!(
        result.comment_body().matches(&t.comment_marker()).count(),
        1
    );
    for output in [result.comment_body(), result.check_summary()] {
        assert!(output.contains("not trusted"));
        for forbidden in [
            t.head_sha(),
            "http",
            "Project",
            "Approval",
            "to import",
            "to add",
            "example.repo",
        ] {
            assert!(!output.contains(forbidden), "{output}");
        }
    }
    assert_eq!(result.check_state(), CheckState::InProgress);
    assert_ne!(result.check_title(), t.check_name());
}

#[test]
fn public_terminal_notices_cancel_checks_without_disclosing_rollout_metadata() {
    let old_target = target();
    for (reason, fact) in [
        (PublicTerminal::Superseded, "new pull request revision"),
        (PublicTerminal::ClosedUnmerged, "closed without merging"),
    ] {
        let rendered = render(&old_target, &AnnotationView::PublicTerminal(reason)).unwrap();
        assert_eq!(rendered.target(), &old_target);
        assert_eq!(
            rendered.check_state(),
            CheckState::Completed(CheckConclusion::Cancelled)
        );
        assert_eq!(
            rendered
                .comment_body()
                .matches(&old_target.comment_marker())
                .count(),
            1
        );
        for output in [rendered.comment_body(), rendered.check_summary()] {
            assert!(output.contains(fact));
            for forbidden in [
                old_target.head_sha(),
                old_target.repository().name(),
                "https://",
                "Project:",
                "Pipeline:",
                "Approval",
                "to add",
            ] {
                assert!(!output.contains(forbidden), "{output}");
            }
        }
    }
}

#[test]
fn plan_without_native_text_shows_counts_without_exposing_json_values_or_identities() {
    let summary = summarize_plan(&json!({"format_version":"1.2", "planned_values":{}, "configuration":{}, "resource_changes":[
        {"address":"resource.secret_instance[\"ADDRESS_SECRET\"]", "mode":"managed", "change":{"actions":["no-op"],"importing":{"id":"IMPORT_SECRET"}}},
        {"address":"resource.update", "mode":"managed", "change":{"actions":["update"],"before":{"value":"BEFORE_SECRET"},"after":{"value":"AFTER_SECRET"}}},
        {"address":"resource.replace", "mode":"managed", "change":{"actions":["delete","create"]}},
    ], "diagnostics": [{"detail":"DIAGNOSTIC_SECRET"}]}), &[42; 32], &BTreeMap::new()).unwrap();
    let plans = [PreviewPlan {
        scope: scope(),
        release: id("preview-run"),
        plan: PlanView::Ready(&summary),
        diff: None,
    }];
    let rendered = render_trusted(
        route(RouteSnapshot::NoMatch),
        Rollout::Open {
            state: PreviewState::Ready,
            plans: &plans,
        },
    );
    assert_eq!(
        rendered.check_state(),
        CheckState::Completed(CheckConclusion::Success)
    );
    assert_eq!(
        rendered.details_url(),
        Some("https://forest.example:8443/orgs/example/projects/infra/releases/preview-run")
    );
    for output in [rendered.comment_body(), rendered.check_summary()] {
        assert!(
            output.contains(
                "**Plan: 1 to add, 1 to change, 1 to destroy; 0 to forget, 1 to replace.**"
            )
        );
        assert!(output.contains("Diff unavailable"));
        assert!(!output.contains("resource#") && !output.contains("SECRET"));
    }
}

#[test]
fn disabled_and_conditional_routes_preserve_provenance_dependencies_and_real_gate_labels() {
    let stages = [
        RouteStage {
            name: label("plan"),
            depends_on: &[],
            gates: &[StageGate::Approval(ApprovalPolicy::Human)],
        },
        RouteStage {
            name: label("apply"),
            depends_on: &[label("plan")],
            gates: &[StageGate::BranchPolicy(PolicyMode::Shadow)],
        },
    ];
    let routes = [
        ResolvedRoute {
            trigger: label("deploy"),
            provenance: Provenance::Preset(label("default")),
            pipeline: Some(label("daily")),
            disposition: RouteDisposition::Disabled {
                target: RouteTarget::Selected(scope()),
                reason: DisabledReason::PipelineDisabled,
            },
            stages: &stages,
        },
        ResolvedRoute {
            trigger: label("maybe"),
            provenance: Provenance::ProjectOverride,
            pipeline: None,
            disposition: RouteDisposition::Conditional {
                target: RouteTarget::Project {
                    project: project(),
                    environment: None,
                },
                first: Condition::MergeActor,
                additional: &[Condition::MergeTitle],
            },
            stages: &[],
        },
    ];
    let rendered = render_trusted(
        route(RouteSnapshot::Resolved(&routes)),
        Rollout::Open {
            state: PreviewState::Pending,
            plans: &[],
        },
    );
    let body = rendered.comment_body();
    for fact in [
        "Base route",
        "Candidate merge route",
        "No trigger matches",
        "Pipeline disabled",
        "Conditional: merge actor unknown, merge title unknown",
        "Preset",
        "Project override",
        "Depends on: <code>plan</code>",
        "Human approval",
        "Branch policy (shadow)",
    ] {
        assert!(body.contains(fact), "missing {fact}: {body}");
    }
    assert!(!body.contains("0 to add"));
}

#[test]
fn matched_empty_and_disabled_routes_omit_unknown_scope_without_claiming_no_match() {
    for environment in [None, Some(label("production"))] {
        let disabled = ResolvedRoute {
            trigger: label("disabled-trigger"),
            provenance: Provenance::Project,
            pipeline: None,
            disposition: RouteDisposition::Disabled {
                target: RouteTarget::Project {
                    project: project(),
                    environment,
                },
                reason: DisabledReason::TriggerDisabled,
            },
            stages: &[],
        };
        let empty = ResolvedRoute {
            trigger: label("empty-trigger"),
            disposition: RouteDisposition::EmptySelection {
                project: project(),
                environment,
            },
            ..disabled
        };
        let routes = [disabled, empty];
        let snapshot = RouteSnapshot::Resolved(&routes);
        let rendered = render_trusted(
            RouteComparison {
                before: snapshot,
                ..route(snapshot)
            },
            Rollout::Open {
                state: PreviewState::Ready,
                plans: &[],
            },
        );
        let output = rendered.check_summary();
        assert!(output.contains("Trigger disabled"));
        assert!(output.contains("No destinations selected"));
        assert!(output.contains("Project: <code>example</code>/<code>infra</code>"));
        assert_eq!(
            output.contains("Environment: <code>production</code>"),
            environment.is_some()
        );
        assert!(!output.contains("Destination:"));
        assert!(!output.contains("No trigger matches"));
    }
}

#[test]
fn service_completion_links_the_exact_release_without_terraform_counts_or_receipts() {
    let stage = StageProgress {
        scope: Scope {
            root: None,
            ..scope()
        },
        release: id("service-release"),
        intent: label("service-intent"),
        stage: id("deploy-prod"),
        approval: None,
        activity: StageActivity::Deployed,
    };
    let rendered = render_trusted(
        route(RouteSnapshot::NoMatch),
        Rollout::Merged {
            merge_sha: CommitSha::parse(SHA).unwrap(),
            plans: &[],
            preview: None,
            state: MergeState::Succeeded,
            step: PipelineStep::Deploy,
            stages: &[stage],
        },
    );
    assert_eq!(
        rendered.check_state(),
        CheckState::Completed(CheckConclusion::Success)
    );
    for output in [rendered.comment_body(), rendered.check_summary()] {
        let (answer, debug) = output.split_once("<summary>Debug</summary>").unwrap();
        assert!(answer.contains("Deployed"));
        assert!(debug.contains("Release: <code>service-release</code>"));
        assert!(answer.contains("[View in Forest](https://forest.example:8443/orgs/example/projects/infra/releases/service-release)"));
        for forbidden in [
            "to import",
            "to add",
            "imported",
            "apply counts",
            "State receipt",
            "state receipt",
            "State version",
            "Apply complete",
        ] {
            assert!(!output.contains(forbidden), "{output}");
        }
    }
}

#[test]
fn approval_eligibility_notification_and_observed_actor_are_distinct_from_exact_apply_receipts() {
    let release = id("release-pin");
    let review_stage = id("plan-prod");
    let eligibility = [label("eligible-person")];
    let notification = [label("notified-person")];
    let approval = Approval {
        eligible: &eligibility,
        notified: &notification,
        state: ApprovalState::Waiting { review_stage },
    };
    let plan = StageProgress {
        scope: scope(),
        release,
        intent: label("intent-19"),
        stage: review_stage,
        approval: Some(approval),
        activity: StageActivity::Plan(PlanView::Pending),
    };
    let pending = render_trusted(
        route(RouteSnapshot::NoMatch),
        Rollout::Merged {
            merge_sha: CommitSha::parse(SHA).unwrap(),
            plans: &[],
            preview: None,
            state: MergeState::WaitingForApproval,
            step: PipelineStep::Approval,
            stages: &[plan],
        },
    );
    assert_eq!(pending.check_state(), CheckState::InProgress);
    assert!(pending.check_summary().contains("[Review in Forest](https://forest.example:8443/orgs/example/projects/infra/releases/release-pin#plan-plan-prod)"));
    let receipt = StateReceipt {
        root: label("root-a"),
        execution: label("run-32"),
        fence: 7,
        state_version: label("pinned-state-134"),
        serial: 12,
        write_sequence: 2,
    };
    let verified = StageProgress {
        approval: Some(Approval {
            state: ApprovalState::Approved {
                actor: label("actual-actor"),
            },
            ..approval
        }),
        activity: StageActivity::Applied {
            counts: Some(ApplyCounts {
                imported: 1,
                added: 2,
                changed: 3,
                destroyed: 4,
            }),
            state: AppliedState::Written {
                first: receipt,
                later: &[],
            },
        },
        ..plan
    };
    let second = StageProgress {
        scope: Scope {
            destination: label("another-cluster"),
            root: Some(label("root-b")),
            ..scope()
        },
        activity: StageActivity::Applied {
            counts: None,
            state: AppliedState::NoWrite {
                starting_version: label("pinned-starting-state"),
            },
        },
        ..verified
    };
    let applied = render_trusted(
        route(RouteSnapshot::NoMatch),
        Rollout::Merged {
            merge_sha: CommitSha::parse(SHA).unwrap(),
            plans: &[],
            preview: None,
            state: MergeState::Succeeded,
            step: PipelineStep::Deploy,
            stages: &[verified, second],
        },
    );
    assert_eq!(
        applied.check_state(),
        CheckState::Completed(CheckConclusion::Success)
    );
    for fact in [
        "Eligible: <code>eligible-person</code>",
        "Notified: <code>notified-person</code>",
        "Approved by <code>actual-actor</code>",
        "<code>release-pin</code>",
        "<code>intent-19</code>",
        "Apply complete!",
        "State version <code>pinned-state-134</code>",
        "serial 12",
        "write 2",
        "1 imported, 2 added, 3 changed, 4 destroyed",
    ] {
        assert!(
            applied.check_summary().contains(fact),
            "missing {fact}: {}",
            applied.check_summary()
        );
    }
    assert!(
        applied
            .check_summary()
            .contains("No new state version. Starting version: <code>pinned-starting-state</code>")
    );
    assert!(
        applied
            .check_summary()
            .contains("Actual apply counts unavailable")
    );
    assert!(!applied.check_summary().contains("0 imported, 0 added"));
    let interrupted = StageProgress {
        activity: StageActivity::Interrupted {
            partial_receipts: &[],
        },
        ..verified
    };
    let failed = render_trusted(
        route(RouteSnapshot::NoMatch),
        Rollout::Merged {
            merge_sha: CommitSha::parse(SHA).unwrap(),
            plans: &[],
            preview: None,
            state: MergeState::Failed,
            step: PipelineStep::Deploy,
            stages: &[interrupted],
        },
    );
    assert_eq!(
        failed.check_state(),
        CheckState::Completed(CheckConclusion::Failure)
    );
    assert!(failed.check_summary().contains("Interrupted"));
    assert!(!failed.check_summary().contains("Apply complete"));
}

#[test]
fn preview_errors_finish_and_unavailable_or_stale_previews_are_neutral() {
    for state in [PreviewState::Stale, PreviewState::Unavailable] {
        let view = render_trusted(
            route(RouteSnapshot::NoMatch),
            Rollout::Open { state, plans: &[] },
        );
        assert_eq!(
            view.check_state(),
            CheckState::Completed(CheckConclusion::Neutral)
        );
        assert_eq!(view.details_url(), None);
    }
    let candidate = RouteSnapshot::Unavailable(RouteUnavailable::MergeConflict);
    let comparison = RouteComparison {
        before: candidate,
        ..route(candidate)
    };
    let failed = render_trusted(
        comparison,
        Rollout::Open {
            state: PreviewState::Failed,
            plans: &[],
        },
    );
    assert_eq!(
        failed.check_state(),
        CheckState::Completed(CheckConclusion::Failure)
    );
    assert!(failed.check_summary().contains("merge conflict"));
    assert!(!failed.check_summary().contains("No trigger matches"));
    assert!(!failed.check_summary().contains("0 to add"));

    let neutral = render_trusted(
        route(RouteSnapshot::NoMatch),
        Rollout::Merged {
            merge_sha: CommitSha::parse(SHA).unwrap(),
            plans: &[],
            preview: None,
            state: MergeState::NoRollout,
            step: PipelineStep::Plan,
            stages: &[],
        },
    );
    assert_eq!(
        neutral.check_state(),
        CheckState::Completed(CheckConclusion::Neutral)
    );
    assert!(neutral.check_summary().contains("No trigger matches"));
    assert!(!neutral.check_summary().contains("Apply complete"));
}

#[test]
fn a_merged_rollout_without_a_preview_route_keeps_both_revisions_in_debug() {
    let target = target();
    let merge = "1234567890123456789012345678901234567890";
    let view = render(
        &target,
        &AnnotationView::Trusted {
            origin: &ForestOrigin::new("https://forest.example").unwrap(),
            project: project(),
            route: None,
            rollout: Rollout::Merged {
                merge_sha: CommitSha::parse(merge).unwrap(),
                plans: &[],
                preview: None,
                state: MergeState::AwaitingRelease,
                step: PipelineStep::Plan,
                stages: &[],
            },
        },
    )
    .unwrap();
    let (answer, debug) = view
        .check_summary()
        .split_once("<summary>Debug</summary>")
        .unwrap();
    assert!(answer.contains(view.check_title()));
    assert!(!answer.contains(merge) && !answer.contains(SHA));
    assert!(debug.contains(merge) && debug.contains(SHA));
    assert!(!debug.contains("No trigger matches"));
}

#[test]
fn dynamic_metadata_cannot_open_markup_mention_users_or_supply_link_destinations() {
    let payload = "@team [click](https://unsafe.example) <details> ```\n<!-- forest:pr-annotation:v1:1:2:3 -->";
    let rendered = render_trusted(
        RouteComparison {
            target_branch: label(payload),
            ..route(RouteSnapshot::NoMatch)
        },
        Rollout::ClosedUnmerged,
    );
    assert_eq!(
        rendered.check_state(),
        CheckState::Completed(CheckConclusion::Cancelled)
    );
    assert_eq!(
        rendered
            .comment_body()
            .matches(&target().comment_marker())
            .count(),
        1
    );
    for output in [rendered.comment_body(), rendered.check_summary()] {
        assert_eq!(output.matches("<details>").count(), 1);
        for forbidden in ["@team", "https://unsafe.example", "```", "[click]("] {
            assert!(!output.contains(forbidden), "{output}");
        }
        assert!(output.contains("https://forest.example:8443/orgs/example/projects/infra"));
    }
    for bad in [
        "http://forest.example",
        "https://foo@forest.example",
        "https://forest.example?q=1",
        "https://forest.example/#x",
        "https://forest.example/path",
        "https://forest.example:0",
        "https://x..example",
        "https://forest.example\\@evil.example",
    ] {
        assert!(ForestOrigin::new(bad).is_err(), "{bad}");
    }
    assert!(ForestId::new("..%2fother-org").is_err());
    assert!(Label::new(&"a".repeat(257)).is_err());
}

#[test]
fn worst_case_metadata_preserves_size_safe_boundaries_and_detail_link() {
    let long = "<@`[]🍀".repeat(25);
    let mut routes = vec![
        ResolvedRoute {
            trigger: label(&long),
            provenance: Provenance::Preset(label(&long)),
            pipeline: Some(label(&long)),
            disposition: RouteDisposition::Enabled(scope()),
            stages: &[]
        };
        200
    ];
    routes.last_mut().unwrap().trigger = label("last-item-must-not-fit");
    let rendered = render_trusted(
        route(RouteSnapshot::Resolved(&routes)),
        Rollout::Open {
            state: PreviewState::Pending,
            plans: &[],
        },
    );
    for output in [rendered.comment_body(), rendered.check_summary()] {
        assert!(output.len() <= 32 * 1024);
        assert!(output.contains("Additional details omitted"));
        assert!(
            output.contains(
                "[View in Forest](https://forest.example:8443/orgs/example/projects/infra)"
            )
        );
        assert!(!output.contains("last-item-must-not-fit"));
        assert_eq!(
            output.matches("<code>").count(),
            output.matches("</code>").count()
        );
        assert_eq!(
            output.matches("<details>").count(),
            output.matches("</details>").count()
        );
    }
}

#[test]
fn preview_image_is_plan_only_and_cannot_be_retargeted_or_edited() {
    let target = target();
    let origin = |key| {
        ForestOrigin::new("https://forest.example")
            .unwrap()
            .with_pipeline_images(key, "cluster")
    };
    let signer = origin(b"test key");
    let plan = PreviewPlan {
        scope: scope(),
        release: id("private-run"),
        plan: PlanView::Pending,
        diff: None,
    };
    let view = render(
        &target,
        &AnnotationView::Trusted {
            origin: &signer,
            project: project(),
            route: None,
            rollout: Rollout::Open {
                state: PreviewState::Pending,
                plans: &[plan],
            },
        },
    )
    .unwrap();
    let image = view
        .comment_body()
        .lines()
        .nth(1)
        .unwrap()
        .strip_prefix("![Forest pipeline](https://forest.example/github/rollout/v1/")
        .unwrap()
        .strip_suffix(')')
        .unwrap();
    let svg = signer.pipeline_svg(image).unwrap();
    assert!(svg.contains("Preview: running"));
    for absent in ["Approval", "Deploy", "private-run", "root-a", "+0", SHA] {
        assert!(!svg.contains(absent));
    }
    assert!(origin(b"a different key").pipeline_svg(image).is_none());
    assert!(origin(b"").pipeline_svg(image).is_none());
    assert!(signer.pipeline_svg(&format!("x{image}")).is_none());
    assert!(signer.pipeline_svg(&"a".repeat(1025)).is_none());
    let other = ForestOrigin::new("https://forest.example")
        .unwrap()
        .with_pipeline_images(b"test key", "other");
    assert!(other.pipeline_svg(image).is_none());
}

#[test]
fn short_plan_is_inline_with_literal_native_text_and_one_highlight() {
    let address = r#"module.shared["<team>"].terraform_data.detached[1]"#;
    let json = json!({"format_version":"1.2", "planned_values":{}, "configuration":{}, "resource_changes":[
        {"address":address, "type":"terraform_data", "name":"detached", "change":{"actions":["forget"]}},
        {"address":"terraform_data.recreated", "type":"terraform_data", "name":"recreated", "change":{"actions":["forget", "create"]}}
    ]});
    let display = format!(
        "OpenTofu will perform the following actions:\n\n  # {address} will be removed from the OpenTofu state but will not be destroyed\n  . resource \"terraform_data\" \"detached\" {{}}\n\n  # terraform_data.recreated will be replaced, as requested - older instance will not be destroyed (lifecycle.destroy = false)\n  ./+ resource \"terraform_data\" \"recreated\" {{}}\n\nPlan: 1 to add, 0 to change, 0 to destroy, 2 to forget.\n"
    );
    let summary = summarize_plan(&json, &[42; 32], &BTreeMap::new()).unwrap();
    let diff = forest_plan_summary::preview::PreviewDiff::from_masked_plan(&display);
    let plans = [PreviewPlan {
        scope: scope(),
        release: id("forget-run"),
        plan: PlanView::Ready(&summary),
        diff: Some(&diff),
    }];
    let origin = ForestOrigin::new("https://forest.example")
        .unwrap()
        .with_configured_pipeline_images(b"test key");
    let target = target();
    let view = render(
        &target,
        &AnnotationView::Trusted {
            origin: &origin,
            project: project(),
            route: None,
            rollout: Rollout::Open {
                state: PreviewState::Ready,
                plans: &plans,
            },
        },
    )
    .unwrap();
    for body in [view.comment_body(), view.check_summary()] {
        let summary = "**Plan: 1 to add, 0 to change, 0 to destroy; 2 to forget, 0 to replace.**";
        let inline = format!("```diff\n{display}```");
        let (_, after_summary) = body.split_once(summary).unwrap();
        assert!(!after_summary.contains(summary));
        assert!(after_summary.contains(&inline));
        assert!(!body.contains("resource#") && !body.contains("#logs"));
        assert_eq!(body.matches("<details>").count(), 1);
        assert!(body.contains("use **Re-run** on the Forest check"));
    }
    let image = view
        .comment_body()
        .lines()
        .nth(1)
        .unwrap()
        .strip_prefix("![Forest pipeline](https://forest.example/github/rollout/v1/")
        .unwrap()
        .strip_suffix(')')
        .unwrap();
    let svg = origin.pipeline_svg(image).unwrap();
    assert!(svg.contains("Preview: complete"));
    assert!(!svg.contains("forget") && !svg.contains("destroy"));
}

#[test]
fn a_large_plan_folds_with_literal_output_and_links_to_its_log() {
    let json = json!({"format_version":"1.2", "planned_values":{}, "configuration":{}, "resource_changes":[
        {"address":"example.gone", "type":"example", "name":"gone", "change":{"actions":["delete"]}}
    ]});
    let summary = summarize_plan(&json, &[42; 32], &BTreeMap::new()).unwrap();
    let display = format!(
        "{}Warning: example diagnostic\n\nOpenTofu will perform the following actions:\n\n  # example.gone will be destroyed\n  - resource \"example\" \"gone\" {{\n      - old = \"value\" -> null\n      - note = \"</code></pre></details> ``` @team\"\n    }}\n\nPlan: 0 to add, 0 to change, 1 to destroy.\n",
        "resource: Refreshing state...\n".repeat(800)
    );
    let diff = forest_plan_summary::preview::PreviewDiff::from_masked_plan(&display);
    let plan = PreviewPlan {
        scope: scope(),
        release: id("destroy-run"),
        plan: PlanView::Ready(&summary),
        diff: Some(&diff),
    };
    let west_display = format!(
        "OpenTofu will perform the following actions:\n\n  # example.gone will be destroyed\n  - resource \"example\" \"gone\" {{\n      - old = <<-EOT\n{}          ~ literal, not an action\n        EOT -> null\n    }}\n   ```\n  ~ changed = \"a\" -> \"b\"\n  + added = \"<value>\"\n\nPlan: 0 to add, 0 to change, 1 to destroy.\n",
        "          old text\n".repeat(32)
    );
    let west_diff = forest_plan_summary::preview::PreviewDiff::from_masked_plan(&west_display);
    let other = PreviewPlan {
        scope: Scope {
            destination: label("west"),
            ..scope()
        },
        release: id("west-run"),
        diff: Some(&west_diff),
        ..plan
    };
    let rendered = render_trusted(
        route(RouteSnapshot::NoMatch),
        Rollout::Open {
            state: PreviewState::Ready,
            plans: &[plan, other],
        },
    );
    let target = target();
    let large = |origin: &ForestOrigin| {
        render(
            &target,
            &AnnotationView::Trusted {
                origin,
                project: project(),
                route: None,
                rollout: Rollout::Merged {
                    merge_sha: CommitSha::parse(SHA).unwrap(),
                    state: MergeState::Succeeded,
                    step: PipelineStep::Deploy,
                    stages: &[],
                    plans: &[plan],
                    preview: Some(other),
                },
            },
        )
        .unwrap()
    };
    let origin = ForestOrigin::new("https://forest.example").unwrap();
    let sealed = large(&origin);
    let visual = large(&origin.with_pipeline_images(b"test key", "cluster"));
    assert!(visual.comment_body().contains("![Forest pipeline]"));
    assert_eq!(visual.check_summary(), sealed.check_summary());
    assert!(visual.comment_body().len() <= 32 * 1024);
    let body = rendered.check_summary();
    assert_eq!(
        rendered.comment_body(),
        format!("{}\n{body}", target.comment_marker())
    );
    let plan_summary = "**Plan: 0 to add, 0 to change, 1 to destroy; 0 to forget, 0 to replace.**";
    let (first, rest) = body.split_once("<details>").unwrap();
    assert!(first.starts_with("**Preview ready**"));
    assert!(first.contains(plan_summary));
    assert!(first.contains(
        "[View in Forest](https://forest.example:8443/orgs/example/projects/infra/releases/destroy-run)"
    ));
    let (details, debug) = rest.split_once("<summary>Debug</summary>").unwrap();
    assert_eq!(body.matches(plan_summary).count(), 2);
    assert_eq!(details.matches("OpenTofu plan").count(), 2);
    assert_eq!(details.matches("Plan excerpt truncated.").count(), 1);
    assert!(details.contains("Warning: example diagnostic\n\nOpenTofu"));
    assert!(details.contains("old = \"value\" -> null"));
    let expected = west_display
        .replace("  - resource", "-   resource")
        .replace("      - old", "-       old")
        .replace("  ~ changed", "!   changed")
        .replace("  + added", "+   added");
    assert!(details.contains(&format!("````diff\n{expected}````")));
    let merged = render_trusted(
        route(RouteSnapshot::NoMatch),
        Rollout::Merged {
            merge_sha: CommitSha::parse(SHA).unwrap(),
            state: MergeState::Succeeded,
            step: PipelineStep::Deploy,
            stages: &[],
            plans: &[plan; 25],
            preview: Some(other),
        },
    );
    let (_, previous) = merged.comment_body().split_once("Last PR preview").unwrap();
    assert!(previous.contains("not for approval"));
    assert!(previous.contains("/west-run#logs") && previous.contains("old = "));
    assert!(!merged.check_summary().contains("Last PR preview"));
    for output in [merged.comment_body(), merged.check_summary()] {
        assert!(output.len() <= 32 * 1024);
        assert!(output.contains(plan_summary) && output.contains("/destroy-run#logs"));
        assert_eq!(
            output.lines().filter(|line| *line == "<details>").count(),
            output.lines().filter(|line| *line == "</details>").count()
        );
        assert_eq!(
            output
                .lines()
                .filter(|line| line.ends_with("`diff"))
                .count(),
            output
                .lines()
                .filter(|line| matches!(*line, "```" | "````"))
                .count()
        );
    }
    assert!(details.contains("/destroy-run#logs)") && details.contains("/west-run#logs)"));
    assert!(debug.contains(SHA) && !debug.contains("resource#"));
    assert!(details.contains("\"</code></pre></details> ``` @team\""));
    assert!(body.len() < 32 * 1024);
    assert_eq!(body.matches("<details>").count(), 3);
    assert_eq!(body.lines().filter(|line| *line == "</details>").count(), 3);
    assert_eq!(body.matches("`diff\n").count(), 2);
    assert_eq!(
        body.lines()
            .filter(|line| matches!(*line, "```" | "````"))
            .count(),
        2
    );

    let long_fence = format!("{west_display}{}\n@team\n", "`".repeat(4096));
    let large_diff = forest_plan_summary::preview::PreviewDiff::from_masked_plan(&long_fence);
    let truncated = render_trusted(
        route(RouteSnapshot::NoMatch),
        Rollout::Open {
            state: PreviewState::Ready,
            plans: &[PreviewPlan {
                diff: Some(&large_diff),
                ..other
            }],
        },
    );
    let body = truncated.comment_body();
    assert!(body.contains(&format!(
        "````diff\n{expected}````\n\nPlan excerpt truncated."
    )));
    assert!(!body.contains("@team"));
}

#[test]
fn plans_follow_input_order_instead_of_prioritizing_destroy() {
    let summary = summarize_plan(&json!({"format_version":"1.2", "planned_values":{}, "configuration":{}, "resource_changes":[
        {"address":"example.gone", "change":{"actions":["delete"]}}
    ]}), &[42; 32], &BTreeMap::new()).unwrap();
    let plans = [
        PreviewPlan {
            scope: scope(),
            release: id("slow"),
            plan: PlanView::Pending,
            diff: None,
        },
        PreviewPlan {
            scope: scope(),
            release: id("danger"),
            plan: PlanView::Ready(&summary),
            diff: None,
        },
    ];
    let rendered = render_trusted(
        route(RouteSnapshot::NoMatch),
        Rollout::Open {
            state: PreviewState::Pending,
            plans: &plans,
        },
    );
    for body in [rendered.comment_body(), rendered.check_summary()] {
        assert!(body.find("/slow)").unwrap() < body.find("/danger)").unwrap());
        assert!(body.contains("Plan pending") && body.contains("1 to destroy"));
    }
}
