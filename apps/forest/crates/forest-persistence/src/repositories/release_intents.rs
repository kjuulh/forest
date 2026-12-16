use sqlx::PgPool;
use uuid::Uuid;

pub async fn policy_inputs(
    db: &PgPool,
    project: Uuid,
    intent: Uuid,
) -> sqlx::Result<(Option<String>, Uuid)> {
    sqlx::query_as(
        "SELECT a.ref->>'commit_branch', i.artifact
         FROM release_intents i JOIN annotations a ON a.id = i.annotation_id
         WHERE i.project_id = $1 AND i.id = $2",
    )
    .bind(project)
    .bind(intent)
    .fetch_one(db)
    .await
}
