use chrono::{DateTime, Utc};
use sqlx::{PgPool, Postgres, QueryBuilder};
use uuid::Uuid;

use crate::queries::get_release_intent::{IntentIdentifier, Scope, Seek};

pub(crate) const DETAIL_JSON_MAX: i32 = 256 * 1024;

#[derive(Clone)]
pub(crate) struct ReleaseIntents(pub(crate) PgPool);

#[derive(sqlx::FromRow)]
pub(crate) struct SlugScope {
    pub(crate) organisation: String,
    pub(crate) project: String,
    pub(crate) artifact_id: Uuid,
}

#[derive(sqlx::FromRow)]
pub(crate) struct Intent {
    pub(crate) id: Uuid,
    pub(crate) project_id: Uuid,
    pub(crate) project: String,
    pub(crate) artifact_id: Uuid,
    pub(crate) annotation_id: Uuid,
    pub(crate) slug: Option<String>,
    pub(crate) created: DateTime<Utc>,
    pub(crate) status: String,
}

#[derive(sqlx::FromRow)]
pub(crate) struct IntentSource {
    pub(crate) stages: Option<serde_json::Value>,
    pub(crate) stage_states: Option<serde_json::Value>,
    pub(crate) too_large: bool,
}

#[derive(sqlx::FromRow)]
pub(crate) struct AnnotationSource {
    pub(crate) slug: String,
    pub(crate) metadata: serde_json::Value,
    pub(crate) source: serde_json::Value,
    pub(crate) context: serde_json::Value,
    pub(crate) reference: serde_json::Value,
    pub(crate) created: DateTime<Utc>,
}

#[derive(sqlx::FromRow)]
pub(crate) struct Step {
    pub(crate) release_id: Uuid,
    pub(crate) stage_id: Option<String>,
    pub(crate) destination_name: String,
    pub(crate) environment: String,
    pub(crate) status: String,
    pub(crate) queued_at: DateTime<Utc>,
    pub(crate) assigned_at: Option<DateTime<Utc>>,
    pub(crate) started_at: Option<DateTime<Utc>>,
    pub(crate) completed_at: Option<DateTime<Utc>>,
    pub(crate) error_message: Option<String>,
    pub(crate) retry_count: Option<i32>,
}

const SUMMARY: &str = "i.id, p.id AS project_id, p.project, i.artifact AS artifact_id, \
                       i.annotation_id, a.slug, i.created, i.status";
const ANNOTATION_JOIN: &str = " LEFT JOIN annotations a ON a.id = i.annotation_id AND a.project_id = p.id AND a.artifact_id = i.artifact ";

impl ReleaseIntents {
    pub(crate) async fn slug_scope(&self, slug: &str) -> sqlx::Result<Option<SlugScope>> {
        sqlx::query_as(
            "SELECT p.organisation, p.project, a.artifact_id FROM annotations a
             JOIN projects p ON p.id = a.project_id WHERE a.slug = $1",
        )
        .bind(slug)
        .fetch_optional(&self.0)
        .await
    }

    pub(crate) async fn project_id(
        &self,
        org_id: Uuid,
        project: &str,
    ) -> sqlx::Result<Option<Uuid>> {
        sqlx::query_scalar(
            "SELECT p.id FROM projects p JOIN organisations o ON o.name = p.organisation
             WHERE o.id = $1 AND p.project = $2",
        )
        .bind(org_id)
        .bind(project)
        .fetch_optional(&self.0)
        .await
    }

    pub(crate) async fn lookup(
        &self,
        scope: &Scope,
        identifier: IntentIdentifier,
    ) -> sqlx::Result<Vec<Intent>> {
        let mut query = QueryBuilder::<Postgres>::new("SELECT ");
        query
            .push(SUMMARY)
            .push(" FROM release_intents i JOIN projects p ON p.id = i.project_id ");
        query.push(ANNOTATION_JOIN);
        constrain_org(&mut query, scope);
        if let Some(project) = &scope.project {
            query.push(" AND p.id = ").push_bind(*project);
        }
        match identifier {
            IntentIdentifier::Exact(id) => {
                query.push(" AND i.id = ").push_bind(id);
            }
            IntentIdentifier::Prefix { from, until } => {
                query.push(" AND i.id >= ").push_bind(from);
                if let Some(until) = until {
                    query.push(" AND i.id < ").push_bind(until);
                }
            }
        }
        query
            .push(" LIMIT 2")
            .build_query_as()
            .fetch_all(&self.0)
            .await
    }

    pub(crate) async fn list(
        &self,
        scope: &Scope,
        artifact_id: Option<Uuid>,
        after: Option<Seek>,
        limit: usize,
    ) -> sqlx::Result<Vec<Intent>> {
        let mut query = QueryBuilder::<Postgres>::new("SELECT ");
        query.push(SUMMARY).push(
            " FROM projects p CROSS JOIN LATERAL (
                SELECT id, artifact, annotation_id, created, status FROM release_intents
                WHERE project_id = p.id",
        );
        if let Some(artifact_id) = artifact_id {
            query.push(" AND artifact = ").push_bind(artifact_id);
        }
        if let Some(after) = after {
            query
                .push(" AND (created, id) < (")
                .push_bind(after.at)
                .push(", ")
                .push_bind(after.id)
                .push(")");
        }
        query
            .push(" ORDER BY created DESC, id DESC LIMIT ")
            .push_bind(limit as i64)
            .push(") i ")
            .push(ANNOTATION_JOIN);
        constrain_org(&mut query, scope);
        if let Some(project) = &scope.project {
            query.push(" AND p.id = ").push_bind(*project);
        }
        query
            .push(" ORDER BY i.created DESC, i.id DESC LIMIT ")
            .push_bind(limit as i64);
        query.build_query_as().fetch_all(&self.0).await
    }

    pub(crate) async fn source(&self, intent: &Intent) -> sqlx::Result<IntentSource> {
        sqlx::query_as(
            "SELECT CASE WHEN size <= $3 THEN stages END AS stages,
                    CASE WHEN size <= $3 THEN stage_states END AS stage_states,
                    size > $3 AS too_large
             FROM (SELECT stages, stage_states,
                          coalesce(octet_length(stages::text), 0) +
                          coalesce(octet_length(stage_states::text), 0) AS size
                   FROM release_intents WHERE id = $1 AND project_id = $2) source",
        )
        .bind(intent.id)
        .bind(intent.project_id)
        .bind(DETAIL_JSON_MAX)
        .fetch_one(&self.0)
        .await
    }

    pub(crate) async fn annotation(
        &self,
        intent: &Intent,
    ) -> sqlx::Result<Option<AnnotationSource>> {
        sqlx::query_as(
            "SELECT slug, metadata, source, context, ref AS reference, created FROM annotations
             WHERE id = $1 AND project_id = $2 AND artifact_id = $3
               AND octet_length(metadata::text) + octet_length(source::text) +
                   octet_length(context::text) + octet_length(ref::text) <= $4",
        )
        .bind(intent.annotation_id)
        .bind(intent.project_id)
        .bind(intent.artifact_id)
        .bind(DETAIL_JSON_MAX)
        .fetch_optional(&self.0)
        .await
    }

    pub(crate) async fn steps(
        &self,
        intent: &Intent,
        organisation: &str,
        after: Option<Seek>,
        limit: usize,
    ) -> sqlx::Result<Vec<Step>> {
        let mut query = QueryBuilder::<Postgres>::new(
            "SELECT s.release_id, s.stage_id, d.name AS destination_name, d.environment,
                    s.status, s.queued_at, s.assigned_at, s.started_at, s.completed_at,
                    left(s.error_message, 1024) AS error_message, NULL::int AS retry_count
             FROM release_states s JOIN destinations d ON d.id = s.destination_id
             WHERE s.release_intent_id = ",
        );
        query
            .push_bind(intent.id)
            .push(" AND s.project_id = ")
            .push_bind(intent.project_id)
            .push(" AND d.organisation = ")
            .push_bind(organisation);
        if let Some(after) = after {
            query
                .push(" AND (s.queued_at, s.release_id) > (")
                .push_bind(after.at)
                .push(", ")
                .push_bind(after.id)
                .push(")");
        }
        query
            .push(" ORDER BY s.queued_at, s.release_id LIMIT ")
            .push_bind(limit as i64)
            .build_query_as()
            .fetch_all(&self.0)
            .await
    }

    pub(crate) async fn requeues(
        &self,
        releases: &[Uuid],
        limit: usize,
    ) -> sqlx::Result<Vec<(Uuid, String)>> {
        sqlx::query_as(
            "SELECT ids.release_id, coalesce(left(e.reason, 1024), '') FROM unnest($1::uuid[]) ids(release_id)
             CROSS JOIN LATERAL (
                 SELECT sequence, payload->>'reason' AS reason FROM release_events
                 WHERE release_id = ids.release_id AND event_type = 'release.requeued'
                 ORDER BY sequence LIMIT $2
             ) e ORDER BY ids.release_id, e.sequence",
        )
        .bind(releases)
        .bind(limit as i64)
        .fetch_all(&self.0)
        .await
    }
}

fn constrain_org(query: &mut QueryBuilder<Postgres>, scope: &Scope) {
    query
        .push(" WHERE p.organisation = (SELECT name FROM organisations WHERE id = ")
        .push_bind(scope.org_id)
        .push(")");
}
