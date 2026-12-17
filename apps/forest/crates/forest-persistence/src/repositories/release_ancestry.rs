use sqlx::PgPool;
use uuid::Uuid;

/// The previous head of a fast-forward push. Forage never annotates forced
/// pushes, so every recorded value is an ancestor of the pushed commit.
pub const BEFORE_KEY: &str = "forest.commit.before";
const MAX_HOPS: i32 = 200;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleasedCommit {
    pub annotation_id: Uuid,
    pub slug: String,
    pub sha: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewerRelease {
    pub commit: ReleasedCommit,
    pub applied: bool,
}

pub async fn released_commit(db: &PgPool, intent: Uuid) -> sqlx::Result<Option<ReleasedCommit>> {
    let row: Option<(Uuid, String, Option<String>)> = sqlx::query_as(
        "SELECT a.id, a.slug, a.ref->>'commit_sha'
           FROM release_intents ri JOIN annotations a ON a.id = ri.annotation_id
          WHERE ri.id = $1",
    )
    .bind(intent)
    .fetch_optional(db)
    .await?;
    Ok(row.and_then(|(annotation_id, slug, sha)| {
        Some(ReleasedCommit {
            annotation_id,
            slug,
            sha: sha.filter(|s| !s.is_empty())?,
        })
    }))
}

/// A missing link answers false, so an unrecorded history never retires a release.
pub async fn contains(
    db: &PgPool,
    project: Uuid,
    newer_annotation: Uuid,
    older_sha: &str,
) -> sqlx::Result<bool> {
    sqlx::query_scalar(
        "WITH RECURSIVE chain(sha, hops) AS (
             SELECT a.ref->>'commit_sha', 0 FROM annotations a WHERE a.id = $1
             UNION
             SELECT p.metadata->>$4, c.hops + 1
               FROM chain c
               JOIN annotations p ON p.project_id = $2 AND p.ref->>'commit_sha' = c.sha
              WHERE c.hops < $5 AND c.sha <> $3 AND p.metadata ? $4
         )
         SELECT EXISTS (SELECT 1 FROM chain WHERE sha = $3)",
    )
    .bind(newer_annotation)
    .bind(project)
    .bind(older_sha)
    .bind(BEFORE_KEY)
    .bind(MAX_HOPS)
    .fetch_one(db)
    .await
}

/// Only releases past admission that deploy to `destination`'s environment and
/// to every environment `intent` deploys to, newest first.
pub async fn newer_on_destination(
    db: &PgPool,
    intent: Uuid,
    project: Uuid,
    destination: Uuid,
) -> sqlx::Result<Vec<NewerRelease>> {
    let rows: Vec<(Uuid, String, Option<String>, bool)> = sqlx::query_as(
        "SELECT a.id, a.slug, a.ref->>'commit_sha',
                bool_or(rs.mode <> 'plan' AND rs.status = 'SUCCEEDED')
           FROM release_intents ri
           JOIN annotations a ON a.id = ri.annotation_id
           JOIN release_states rs
             ON rs.release_intent_id = ri.id AND rs.destination_id = $3
          WHERE ri.project_id = $2
            AND ri.id <> $1
            AND ri.created > (SELECT created FROM release_intents WHERE id = $1)
            AND NOT a.metadata ? 'forest_pr_preview'
            AND rs.status IN ('ASSIGNED', 'RUNNING', 'SUCCEEDED')
            AND (ri.status = 'ACTIVE' OR (rs.mode <> 'plan' AND rs.status = 'SUCCEEDED'))
            AND (ri.stages IS NULL OR EXISTS (
                  SELECT 1 FROM jsonb_each(ri.stages) s, destinations d
                   WHERE d.id = $3 AND s.value->>'type' = 'deploy'
                     AND s.value->>'environment' = d.environment))
            AND NOT EXISTS (
                  SELECT 1 FROM release_intents o, jsonb_each(o.stages) os
                   WHERE o.id = $1 AND os.value->>'type' = 'deploy'
                     AND NOT EXISTS (
                           SELECT 1 FROM jsonb_each(ri.stages) ns
                            WHERE ns.value->>'type' = 'deploy'
                              AND ns.value->>'environment' = os.value->>'environment'))
          GROUP BY a.id, a.slug, a.ref, ri.created
          ORDER BY ri.created DESC
          LIMIT 20",
    )
    .bind(intent)
    .bind(project)
    .bind(destination)
    .fetch_all(db)
    .await?;
    Ok(rows
        .into_iter()
        .filter_map(|(annotation_id, slug, sha, applied)| {
            Some(NewerRelease {
                commit: ReleasedCommit {
                    annotation_id,
                    slug,
                    sha: sha.filter(|s| !s.is_empty())?,
                },
                applied,
            })
        })
        .collect())
}

/// Whether `newer` deploys to `destination`'s environment and to every
/// environment `older` deploys to.
pub async fn covers(
    db: &PgPool,
    newer: Uuid,
    older: Uuid,
    destination: Uuid,
) -> sqlx::Result<bool> {
    sqlx::query_scalar(
        "SELECT (ri.stages IS NULL OR EXISTS (
                  SELECT 1 FROM jsonb_each(ri.stages) s, destinations d
                   WHERE d.id = $3 AND s.value->>'type' = 'deploy'
                     AND s.value->>'environment' = d.environment))
            AND NOT EXISTS (
                  SELECT 1 FROM release_intents o, jsonb_each(o.stages) os
                   WHERE o.id = $2 AND os.value->>'type' = 'deploy'
                     AND NOT EXISTS (
                           SELECT 1 FROM jsonb_each(ri.stages) ns
                            WHERE ns.value->>'type' = 'deploy'
                              AND ns.value->>'environment' = os.value->>'environment'))
           FROM release_intents ri WHERE ri.id = $1",
    )
    .bind(newer)
    .bind(older)
    .bind(destination)
    .fetch_optional(db)
    .await
    .map(|covers| covers.unwrap_or(false))
}
