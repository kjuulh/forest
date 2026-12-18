use forest_persistence::repositories::integration_events::{
    IntegrationEventReads, PgIntegrationEventReads,
};
use forest_server::services::{
    change_evidence::{ChangeEvidence, ChangeKind, ChangedResource},
    integration_events::{self, IntegrationEvents},
    release_event_store::{EventPayload, ReleaseEventStoreState, ReleaseEventType},
};
use uuid::Uuid;

use crate::accepttest::fixtures::{Fixture, GivenReleaseFlow, testcase};
use crate::accepttest::release_flow::ReleaseFlowData;

struct Project {
    fixture: Fixture,
    organisation: String,
    project_id: Uuid,
    destination_id: Uuid,
    artifact_id: Uuid,
}

async fn an_annotated_project() -> anyhow::Result<Project> {
    let (given, _, _) = testcase::<ReleaseFlowData>().await?;
    let suffix = Uuid::now_v7();
    let organisation = format!("test-org-{suffix}");
    let destination = format!("events-dest-{suffix}");
    let given = given
        .a_registered_user()
        .await
        .an_organisation(&organisation)
        .await
        .an_environment("dev")
        .await
        .a_destination_of_type(&destination, "dev", "forest/noop@1")
        .await
        .an_uploaded_artifact()
        .await
        .an_annotated_release()
        .await;

    let fixture = given.fixture().clone();
    let artifact_id: Uuid = given.data().artifact_id.parse()?;
    let project_id =
        sqlx::query_scalar("SELECT project_id FROM annotations WHERE artifact_id = $1")
            .bind(artifact_id)
            .fetch_one(&fixture.db)
            .await?;
    let destination_id = sqlx::query_scalar("SELECT id FROM destinations WHERE name = $1")
        .bind(&destination)
        .fetch_one(&fixture.db)
        .await?;

    Ok(Project {
        fixture,
        organisation,
        project_id,
        destination_id,
        artifact_id,
    })
}

impl Project {
    async fn a_running_release(&self, mode: &str) -> Uuid {
        let intent_id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO release_intents (id, artifact, annotation_id, project_id, status)
             VALUES ($1, $2, $3, $4, 'ACTIVE')",
        )
        .bind(intent_id)
        .bind(self.artifact_id)
        .bind(Uuid::now_v7())
        .bind(self.project_id)
        .execute(&self.fixture.db)
        .await
        .expect("insert intent");

        let release_id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO release_states (
                release_id, release_intent_id, project_id, destination_id, artifact_id,
                status, mode, assigned_at, started_at, last_heartbeat_at
             ) VALUES ($1, $2, $3, $4, $5, 'RUNNING', $6, now(), now(), now())",
        )
        .bind(release_id)
        .bind(intent_id)
        .bind(self.project_id)
        .bind(self.destination_id)
        .bind(self.artifact_id)
        .bind(mode)
        .execute(&self.fixture.db)
        .await
        .expect("insert release");
        release_id
    }

    async fn evidence(&self, release_id: Uuid, kind: ChangeKind) {
        self.service()
            .record_evidence(
                release_id,
                ChangeEvidence {
                    kind,
                    resources: vec![ChangedResource {
                        address: "module.svc.aws_ecs_service.service".into(),
                        resource_type: "aws_ecs_service".into(),
                        actions: vec!["update".into()],
                        attributes: vec!["task_definition".into()],
                    }],
                },
            )
            .await
            .expect("record evidence");
    }

    fn service(&self) -> IntegrationEvents {
        IntegrationEvents::new(
            self.fixture.db.clone(),
            self.fixture.state.event_store.clone(),
        )
    }

    async fn finish(&self, release_id: Uuid, event: ReleaseEventType) {
        let error_message = (event == ReleaseEventType::Failed).then(|| "apply failed".into());
        self.fixture
            .state
            .release_event_store()
            .emit_event(
                release_id,
                event,
                EventPayload {
                    error_message,
                    ..Default::default()
                },
                None,
            )
            .await
            .expect("emit");
        self.service()
            .record_outcome(release_id)
            .await
            .expect("record outcome");
    }

    async fn events(&self, release_id: Uuid) -> Vec<(String, serde_json::Value)> {
        sqlx::query_as("SELECT event_type, payload FROM integration_events WHERE release_id = $1")
            .bind(release_id)
            .fetch_all(&self.fixture.db)
            .await
            .expect("events")
    }

    async fn announcements(&self, event_id: &str) -> Vec<serde_json::Value> {
        sqlx::query_scalar(
            "SELECT metadata FROM org_events
             WHERE organisation = $1 AND resource_type = 'integration_event' AND resource_id = $2",
        )
        .bind(&self.organisation)
        .bind(event_id)
        .fetch_all(&self.fixture.db)
        .await
        .expect("org events")
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_succeeded_rollout_writes_one_deployment_event_with_its_release_context()
-> anyhow::Result<()> {
    let p = an_annotated_project().await?;
    let release = p.a_running_release("deploy").await;
    p.evidence(release, ChangeKind::Rollout).await;

    p.finish(release, ReleaseEventType::Succeeded).await;

    let events = p.events(release).await;
    assert_eq!(events.len(), 1);
    let (event_type, payload) = &events[0];
    assert_eq!(event_type, "deployment.succeeded");
    assert_eq!(payload["schema"], integration_events::SCHEMA_V1);
    assert_eq!(payload["organisation"], p.organisation.as_str());
    assert_eq!(payload["project"], "test-project");
    assert_eq!(payload["environment"], "dev");
    assert_eq!(payload["destination"]["type"], "forest/noop@1");
    assert_eq!(payload["release"]["id"], release.to_string());
    assert_eq!(payload["version"], "1.0.0");
    assert_eq!(payload["revision"]["commit_sha"], "abc123def456");
    assert_eq!(payload["revision"]["branch"], "main");
    assert_eq!(payload["changes"]["kind"], "rollout");
    assert_eq!(payload["error"], serde_json::Value::Null);

    let id = payload["id"].as_str().unwrap();
    let announced = p.announcements(id).await;
    assert_eq!(
        announced.len(),
        1,
        "durable subscribers learn of it exactly once"
    );
    let carried: serde_json::Value =
        serde_json::from_str(announced[0]["payload"].as_str().unwrap())?;
    assert_eq!(&carried, payload);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_rollout_writes_a_failed_deployment_event_with_the_error() -> anyhow::Result<()> {
    let p = an_annotated_project().await?;
    let release = p.a_running_release("deploy").await;
    p.evidence(release, ChangeKind::Rollout).await;

    p.finish(release, ReleaseEventType::Failed).await;

    let events = p.events(release).await;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].0, "deployment.failed");
    assert_eq!(events[0].1["error"], "apply failed");
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn an_apply_that_changed_nothing_writes_no_event() -> anyhow::Result<()> {
    let p = an_annotated_project().await?;
    let release = p.a_running_release("deploy").await;
    p.evidence(release, ChangeKind::None).await;

    p.finish(release, ReleaseEventType::Succeeded).await;

    assert!(p.events(release).await.is_empty());
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn an_infrastructure_only_change_writes_no_event() -> anyhow::Result<()> {
    let p = an_annotated_project().await?;
    let release = p.a_running_release("deploy").await;
    p.evidence(release, ChangeKind::Infrastructure).await;

    p.finish(release, ReleaseEventType::Succeeded).await;

    assert!(p.events(release).await.is_empty());
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_release_without_evidence_writes_no_event() -> anyhow::Result<()> {
    let p = an_annotated_project().await?;
    let release = p.a_running_release("deploy").await;

    p.finish(release, ReleaseEventType::Succeeded).await;

    assert!(p.events(release).await.is_empty());
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_plan_stage_writes_no_event_even_when_it_plans_a_rollout() -> anyhow::Result<()> {
    let p = an_annotated_project().await?;
    let release = p.a_running_release("plan").await;
    p.evidence(release, ChangeKind::Rollout).await;

    p.finish(release, ReleaseEventType::Succeeded).await;

    assert!(p.events(release).await.is_empty());
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn recording_the_same_outcome_twice_keeps_one_event() {
    let p = an_annotated_project().await.unwrap();
    let release = p.a_running_release("deploy").await;
    p.evidence(release, ChangeKind::Rollout).await;
    p.finish(release, ReleaseEventType::Succeeded).await;

    let again = p.service().record_outcome(release).await.unwrap();

    assert!(!again);
    assert_eq!(p.events(release).await.len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_recorder_catches_up_on_a_finished_rollout_nobody_recorded() {
    let p = an_annotated_project().await.unwrap();
    let release = p.a_running_release("deploy").await;
    p.evidence(release, ChangeKind::Rollout).await;
    p.fixture
        .state
        .release_event_store()
        .emit_event(
            release,
            ReleaseEventType::Succeeded,
            EventPayload::default(),
            None,
        )
        .await
        .unwrap();
    assert!(
        p.events(release).await.is_empty(),
        "the release commits without the event"
    );

    p.service().record_pending().await.unwrap();

    let events = p.events(release).await;
    assert_eq!(events.len(), 1);
    assert_eq!(
        events[0].1["id"],
        forest_server::domains::release_integration::event_id(release, "deployment.succeeded")
            .to_string()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn recent_events_are_listed_newest_first_for_the_organisation_only() -> anyhow::Result<()> {
    let p = an_annotated_project().await?;
    let other = an_annotated_project().await?;
    for _ in 0..2 {
        let release = p.a_running_release("deploy").await;
        p.evidence(release, ChangeKind::Rollout).await;
        p.finish(release, ReleaseEventType::Succeeded).await;
    }
    let foreign = other.a_running_release("deploy").await;
    other.evidence(foreign, ChangeKind::Rollout).await;
    other.finish(foreign, ReleaseEventType::Succeeded).await;

    let listed = IntegrationEventReads::new(PgIntegrationEventReads::new(p.fixture.db.clone()))
        .list_recent(&p.organisation, None, 20)
        .await?;

    assert_eq!(listed.len(), 2);
    assert!(listed.iter().all(|e| e.organisation == p.organisation));
    assert!(
        listed[0].occurred_at >= listed[1].occurred_at,
        "newest first"
    );
    Ok(())
}
