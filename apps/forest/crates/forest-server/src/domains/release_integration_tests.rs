use mire::{AggregateRoot, Command};
use serde_json::json;

use super::*;

fn evidence(kind: ChangeKind) -> ChangeEvidence {
    ChangeEvidence {
        kind,
        resources: vec![ChangedResource {
            address: "aws_ecs_service.service".into(),
            resource_type: "aws_ecs_service".into(),
            actions: vec!["update".into()],
            attributes: vec!["task_definition".into()],
        }],
    }
}

fn context(outcome: Outcome, deploy_mode: bool) -> Box<ReleaseContext> {
    Box::new(ReleaseContext {
        release_id: Uuid::nil(),
        intent_id: Uuid::nil(),
        artifact_id: Uuid::nil(),
        deploy_mode,
        outcome,
        organisation: "acme".into(),
        project: "svc".into(),
        environment: "dev".into(),
        destination_name: "dev/ecs".into(),
        destination_type: "forest/terraform@1".into(),
        slug: Some("slug".into()),
        started_at: None,
        completed_at: "2026-12-02T12:00:00Z".parse().unwrap(),
        error: Some("apply failed".into()),
        reference: json!({"commit_sha": "abc", "commit_branch": "main"}),
        source: json!({"username": "alice"}),
    })
}

fn with_evidence(kind: ChangeKind) -> AggregateRoot<ReleaseIntegration> {
    let mut root = AggregateRoot::<ReleaseIntegration>::new("r".into());
    let events = ReleaseIntegrationCommand::RecordEvidence {
        evidence: evidence(kind),
        at: "2026-12-02T11:59:00Z".parse().unwrap(),
    }
    .handle(&root.state)
    .unwrap();
    root.record_many(events);
    root
}

fn outcome(
    root: &AggregateRoot<ReleaseIntegration>,
    o: Outcome,
    deploy: bool,
) -> Vec<ReleaseIntegrationEvent> {
    ReleaseIntegrationCommand::RecordOutcome {
        context: context(o, deploy),
    }
    .handle(&root.state)
    .unwrap()
}

#[test]
fn a_succeeded_rollout_records_one_deployment_event() {
    let root = with_evidence(ChangeKind::Rollout);

    let events = outcome(&root, Outcome::Succeeded, true);

    let [
        ReleaseIntegrationEvent::DeploymentRecorded {
            event_type,
            payload,
            ..
        },
    ] = &events[..]
    else {
        panic!("{events:?}");
    };
    assert_eq!(event_type, "deployment.succeeded");
    assert_eq!(payload["schema"], SCHEMA_V1);
    assert_eq!(payload["version"], "abc", "falls back to the commit");
    assert_eq!(payload["error"], serde_json::Value::Null);
}

#[test]
fn a_failed_rollout_carries_its_error() {
    let events = outcome(&with_evidence(ChangeKind::Rollout), Outcome::Failed, true);

    let [ReleaseIntegrationEvent::DeploymentRecorded { payload, .. }] = &events[..] else {
        panic!("{events:?}");
    };
    assert_eq!(payload["error"], "apply failed");
}

#[test]
fn no_change_infrastructure_plan_mode_or_missing_evidence_records_nothing() {
    assert!(outcome(&with_evidence(ChangeKind::None), Outcome::Succeeded, true).is_empty());
    assert!(
        outcome(
            &with_evidence(ChangeKind::Infrastructure),
            Outcome::Succeeded,
            true
        )
        .is_empty()
    );
    assert!(
        outcome(
            &with_evidence(ChangeKind::Rollout),
            Outcome::Succeeded,
            false
        )
        .is_empty()
    );
    let empty = AggregateRoot::<ReleaseIntegration>::new("r".into());
    assert!(outcome(&empty, Outcome::Succeeded, true).is_empty());
}

#[test]
fn recording_the_outcome_again_records_nothing() {
    let mut root = with_evidence(ChangeKind::Rollout);
    let first = outcome(&root, Outcome::Succeeded, true);
    root.record_many(first);

    assert!(outcome(&root, Outcome::Succeeded, true).is_empty());
    assert!(outcome(&root, Outcome::Failed, true).is_empty());
}

#[test]
fn the_event_id_is_the_same_for_the_same_release_and_outcome() {
    let release = Uuid::now_v7();
    assert_eq!(
        event_id(release, "deployment.succeeded"),
        event_id(release, "deployment.succeeded")
    );
    assert_ne!(
        event_id(release, "deployment.succeeded"),
        event_id(release, "deployment.failed")
    );
}

#[test]
fn evidence_events_never_carry_values() {
    let json = serde_json::to_string(&ReleaseIntegrationEvent::EvidenceRecorded {
        kind: ChangeKind::Rollout,
        resources: evidence(ChangeKind::Rollout).resources,
        recorded_at: "2026-12-02T12:00:00Z".parse().unwrap(),
    })
    .unwrap();
    assert!(json.contains("task_definition"));
    assert!(!json.contains("before") && !json.contains("after"));
}
