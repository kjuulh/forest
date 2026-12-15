//! Read current identities rather than inferring the environment from a destination name.
use forest_domain::native_route::Route;
use serde_json::Value;
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

#[derive(sqlx::FromRow)]
pub struct Authority {
    pub reference: Value,
    pub items: Option<Value>,
    pub stages: Value,
}

/// The selected enabled pipeline must be the only one targeting this environment.
/// A second annotation for the artifact also invalidates the operator's attestation.
pub async fn authority(
    pool: &PgPool,
    route: &Route,
    artifact: Uuid,
    annotation: Uuid,
) -> Result<Option<Authority>, sqlx::Error> {
    sqlx::query_as(
        "SELECT a.ref AS reference, a.deployment_items AS items, rp.stages
         FROM projects p
         JOIN annotations a ON a.project_id = p.id AND a.id = $1 AND a.artifact_id = $2
         JOIN environments e ON e.organisation = p.organisation AND e.id = $3 AND e.name = $4
         JOIN destinations d ON d.organisation = p.organisation AND d.environment_id = e.id
           AND d.environment = e.name AND d.id = $5 AND d.name = $6
         JOIN release_pipelines rp ON rp.project_id = p.id AND rp.id = $7 AND rp.name = d.name AND rp.enabled
         WHERE p.id = $8 AND p.organisation = $9 AND p.project = $10
           AND d.type_organisation = 'forest' AND d.type_name = 'terraform' AND d.type_version = 1
           AND NOT EXISTS (SELECT 1 FROM annotations other WHERE other.artifact_id = $2 AND other.id <> a.id)
           AND NOT EXISTS (
               SELECT 1 FROM release_pipelines other CROSS JOIN LATERAL jsonb_each(other.stages) node
               WHERE other.project_id = p.id AND other.enabled AND other.id <> rp.id
                 AND node.value->>'environment' = e.name
           )"
    )
    .bind(annotation).bind(artifact).bind(route.environment_id).bind(&route.environment)
    .bind(route.destination_id).bind(&route.destination).bind(route.pipeline_id)
    .bind(route.project_id).bind(&route.organisation).bind(&route.project)
    .fetch_optional(pool).await
}

/// A concurrent insert can win the per-artifact upsert. Check its actual scope in the same transaction.
pub async fn same_intent(
    db: &mut PgConnection,
    intent: Uuid,
    annotation: Uuid,
    project: Uuid,
    stages: &Value,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar("SELECT annotation_id = $2 AND project_id = $3 AND stages = $4 FROM release_intents WHERE id = $1")
        .bind(intent).bind(annotation).bind(project).bind(stages).fetch_one(db).await
}

/// Both execution paths carry a release identity. A missing row is not a legacy release.
pub async fn execution_receipt(
    pool: &PgPool,
    release: Uuid,
    artifact: Uuid,
) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT jsonb_path_query_first(i.stages, '$.*.native_receipt') #>> '{}'
         FROM release_states r JOIN release_intents i ON i.id = r.release_intent_id
         WHERE r.release_id = $1 AND r.artifact_id = $2 AND i.artifact = $2",
    )
    .bind(release)
    .bind(artifact)
    .fetch_one(pool)
    .await
}

#[derive(sqlx::FromRow)]
pub struct Dispatch {
    pub branch: Option<String>,
    pub organisation: String,
    pub project: String,
    pub annotation_id: Uuid,
    pub stage: Option<String>,
    pub stages: Option<Value>,
    pub states: Option<Value>,
    pub active: bool,
}

/// A receipt survives removal of the operator catalog. Do not fetch the full DAG for ordinary jobs.
pub async fn dispatch(pool: &PgPool, release: Uuid) -> Result<Dispatch, sqlx::Error> {
    sqlx::query_as(
        "SELECT a.ref->>'commit_branch' AS branch, p.organisation, p.project, i.annotation_id,
                r.stage_id AS stage, i.status = 'ACTIVE' AS active,
                CASE WHEN guarded THEN i.stages END AS stages,
                CASE WHEN guarded THEN i.stage_states END AS states
         FROM release_states r
         JOIN release_intents i ON i.id = r.release_intent_id AND i.project_id = r.project_id AND i.artifact = r.artifact_id
         JOIN annotations a ON a.id = i.annotation_id
         JOIN projects p ON p.id = i.project_id
         CROSS JOIN LATERAL (SELECT jsonb_path_exists(i.stages, '$.*.native_receipt') AS guarded) guard
         WHERE r.release_id = $1"
    ).bind(release).fetch_one(pool).await
}
