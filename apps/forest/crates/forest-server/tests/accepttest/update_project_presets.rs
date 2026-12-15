use std::time::Duration;

use forest_domain::{policies::aggregate as policy, triggers};
use forest_grpc_interface::{
    CreateOrganisationRequest, CreateProjectRequest, ProjectMetadata, RegisterRequest,
    UpdateProjectRequest,
};
use serde_json::{Value, json};
use sqlx::PgPool;
use tonic::{Code, Request, Status};
use uuid::Uuid;

use super::fixtures::{Fixture, fixture_without_scheduler};

struct Project {
    fx: Fixture,
    token: String,
    id: Uuid,
}

impl Project {
    async fn create(db: PgPool) -> anyhow::Result<Self> {
        let fx = fixture_without_scheduler(db).await?;
        let token = fx
            .users()
            .register(RegisterRequest {
                username: "preset-owner".into(),
                email: "preset-owner@test.com".into(),
                password: "TestPassword123!".into(),
            })
            .await?
            .into_inner()
            .tokens
            .unwrap()
            .access_token;
        fx.organisations()
            .create_organisation(authenticated(
                &token,
                CreateOrganisationRequest {
                    name: "preset-org".into(),
                },
            ))
            .await?;
        fx.releases()
            .create_project(authenticated(
                &token,
                CreateProjectRequest {
                    organisation: "preset-org".into(),
                    project: "api".into(),
                },
            ))
            .await?;
        let id = sqlx::query_scalar(
            "SELECT id FROM projects WHERE organisation = 'preset-org' AND project = 'api'",
        )
        .fetch_one(&fx.db)
        .await?;
        Ok(Self { fx, token, id })
    }

    async fn add_preset(&self, name: &str, stages: Value) -> anyhow::Result<()> {
        sqlx::query("INSERT INTO organisation_rule_sets (organisation, name, selector, policies, triggers, release_pipelines)
            VALUES ('preset-org', $1, '{\"tags\":[\"backend\"]}', $2, $3, $4)")
            .bind(name)
            .bind(json!([{"name":"main-only", "enabled":true, "policy_type":"branch_restriction", "config":{"branch_pattern":"^main$", "target_environment":"prod"}}]))
            .bind(json!([{"name":"deploy", "enabled":false, "use_pipeline":true, "force_release":false}]))
            .bind(json!([{"name":"delivery", "enabled":true, "stages":stages}]))
            .execute(&self.fx.db).await?;
        Ok(())
    }

    async fn update(&self, select_preset: bool) -> Result<(), Status> {
        self.fx
            .releases()
            .update_project(authenticated(
                &self.token,
                UpdateProjectRequest {
                    organisation: "preset-org".into(),
                    project: "api".into(),
                    readme: Some("new readme".into()),
                    description: Some("new description".into()),
                    visibility: Some("public".into()),
                    metadata: Some(ProjectMetadata {
                        tags: if select_preset {
                            vec!["backend".into()]
                        } else {
                            vec![]
                        },
                        ..Default::default()
                    }),
                },
            ))
            .await?;
        Ok(())
    }

    async fn fields(&self) -> anyhow::Result<(String, String, String, Value)> {
        Ok(sqlx::query_as(
            "SELECT readme, description, visibility, metadata FROM projects WHERE id = $1",
        )
        .bind(self.id)
        .fetch_one(&self.fx.db)
        .await?)
    }

    async fn resources(&self) -> anyhow::Result<Vec<(String, Uuid, bool, bool)>> {
        Ok(sqlx::query_as("SELECT actual.kind, actual.id, actual.enabled, owner.id IS NOT NULL
            FROM (
                SELECT 'policy' AS kind, id, enabled FROM policies WHERE project_id = $1
                UNION ALL SELECT 'trigger', id, enabled FROM triggers WHERE project_id = $1
                UNION ALL SELECT 'release_pipeline', id, enabled FROM release_pipelines WHERE project_id = $1
            ) actual LEFT JOIN organisation_rule_set_materializations owner
            ON owner.resource_type = actual.kind AND owner.resource_id = actual.id
            ORDER BY actual.kind, actual.id")
            .bind(self.id).fetch_all(&self.fx.db).await?)
    }
}

fn authenticated<T>(token: &str, message: T) -> Request<T> {
    let mut request = Request::new(message);
    request
        .metadata_mut()
        .insert("authorization", format!("Bearer {token}").parse().unwrap());
    request
}

fn wait_stage() -> Value {
    json!({"pause":{"type":"wait", "duration_seconds":10}})
}

#[sqlx::test(migrations = "./migrations")]
async fn an_invalid_later_preset_leaves_project_fields_and_resources_unchanged(
    db: PgPool,
) -> anyhow::Result<()> {
    let project = Project::create(db).await?;
    project.add_preset("a-valid", wait_stage()).await?;
    project
        .add_preset(
            "z-invalid",
            json!({"pause":{"type":"wait", "duration_seconds":10, "depends_on":["missing"]}}),
        )
        .await?;
    let before = project.fields().await?;

    let error = project.update(true).await.unwrap_err();
    assert_eq!(error.code(), Code::Internal);
    assert_eq!(error.message(), "reconcile org rule sets for project");
    assert_eq!(project.fields().await?, before);
    assert!(project.resources().await?.is_empty());
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
async fn an_apply_failure_rolls_back_project_fields_resources_and_events(
    db: PgPool,
) -> anyhow::Result<()> {
    let project = Project::create(db).await?;
    project.add_preset("backend", wait_stage()).await?;
    sqlx::query("ALTER TABLE organisation_rule_set_materializations ADD CONSTRAINT refuse_trigger CHECK (resource_type <> 'trigger')")
        .execute(&project.fx.db).await?;

    let before = project.fields().await?;
    let updated = sqlx::query_scalar::<_, chrono::DateTime<chrono::Utc>>(
        "SELECT updated FROM projects WHERE id = $1",
    );
    let before_updated = updated.bind(project.id).fetch_one(&project.fx.db).await?;

    let error = project.update(true).await.unwrap_err();
    assert_eq!(error.code(), Code::Internal);
    assert_eq!(error.message(), "reconcile org rule sets for project");
    assert_eq!(project.fields().await?, before);
    let after_updated: chrono::DateTime<chrono::Utc> =
        sqlx::query_scalar("SELECT updated FROM projects WHERE id = $1")
            .bind(project.id)
            .fetch_one(&project.fx.db)
            .await?;
    assert_eq!(after_updated, before_updated);
    assert!(project.resources().await?.is_empty());
    let owners: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM organisation_rule_set_materializations WHERE project_id = $1",
    )
    .bind(project.id)
    .fetch_one(&project.fx.db)
    .await?;
    assert_eq!(owners, 0);
    let events = &project.fx.state.event_store;
    assert!(
        events
            .load::<policy::PolicyAggregate>(&policy::stream_key(&project.id, "main-only"))
            .await?
            .is_none()
    );
    assert!(
        events
            .load::<triggers::TriggerAggregate>(&triggers::stream_key(&project.id, "deploy"))
            .await?
            .is_none()
    );

    sqlx::query(
        "ALTER TABLE organisation_rule_set_materializations DROP CONSTRAINT refuse_trigger",
    )
    .execute(&project.fx.db)
    .await?;
    project.update(true).await?;
    assert_project_update_committed(&project).await?;
    let complete = assert_all_resources(&project).await?;
    project.update(true).await?;
    assert_eq!(project.resources().await?, complete);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
async fn a_successful_tag_change_adds_and_removes_the_selected_preset(
    db: PgPool,
) -> anyhow::Result<()> {
    let project = Project::create(db).await?;
    project.add_preset("backend", wait_stage()).await?;

    project.update(true).await?;
    assert_project_update_committed(&project).await?;
    assert_all_resources(&project).await?;

    project.update(false).await?;
    assert!(project.resources().await?.is_empty());
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
async fn an_update_without_metadata_reconciles_the_tags_written_by_a_preceding_writer(
    db: PgPool,
) -> anyhow::Result<()> {
    let project = Project::create(db).await?;
    project.add_preset("backend", wait_stage()).await?;
    let mut writer = project.fx.db.begin().await?;
    sqlx::query("UPDATE projects SET metadata = $2 WHERE id = $1")
        .bind(project.id)
        .bind(json!({"tags": ["backend"]}))
        .execute(&mut *writer)
        .await?;

    let mut client = project.fx.releases();
    let request = authenticated(
        &project.token,
        UpdateProjectRequest {
            organisation: "preset-org".into(),
            project: "api".into(),
            description: Some("updated without metadata".into()),
            ..Default::default()
        },
    );
    let update = tokio::spawn(async move { client.update_project(request).await });
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let waiting: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM pg_stat_activity WHERE datname = current_database()
                    AND query LIKE '%UPDATE projects%' AND cardinality(pg_blocking_pids(pid)) > 0)",
            )
            .fetch_one(&project.fx.db)
            .await?;
            if waiting {
                return Ok::<(), sqlx::Error>(());
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await??;
    writer.commit().await?;
    update.await??;

    let (_, description, _, metadata) = project.fields().await?;
    assert_eq!(description, "updated without metadata");
    assert_eq!(metadata, json!({"tags": ["backend"]}));
    assert_all_resources(&project).await?;
    Ok(())
}

async fn assert_project_update_committed(project: &Project) -> anyhow::Result<()> {
    assert_eq!(
        project.fields().await?,
        (
            "new readme".into(),
            "new description".into(),
            "public".into(),
            json!({"tags":["backend"]})
        )
    );
    Ok(())
}

async fn assert_all_resources(
    project: &Project,
) -> anyhow::Result<Vec<(String, Uuid, bool, bool)>> {
    let complete = project.resources().await?;
    assert_eq!(
        complete
            .iter()
            .map(|(kind, _, enabled, owned)| (kind.as_str(), *enabled, *owned))
            .collect::<Vec<_>>(),
        [
            ("policy", true, true),
            ("release_pipeline", true, true),
            ("trigger", false, true)
        ]
    );
    Ok(complete)
}
