use anyhow::Context;
use async_trait::async_trait;
use sqlx::{PgPool, Row};
use uuid::Uuid;

use super::{ReleaseSignalRepository, ReleaseSignalsError, SignalRecord};

pub struct PgReleaseSignals(PgPool);

impl PgReleaseSignals {
    pub fn new(db: PgPool) -> Self {
        Self(db)
    }
}

#[async_trait]
impl ReleaseSignalRepository for PgReleaseSignals {
    async fn report(
        &self,
        release_intent_id: Uuid,
        release_id: Uuid,
        organisation: &str,
        project: &str,
        signal: &SignalRecord,
    ) -> Result<(), ReleaseSignalsError> {
        sqlx::query(
            r#"
        INSERT INTO release_signals
            (release_intent_id, release_id, organisation, project,
             destination_name, environment, name, status, detail,
             reported_by, observed_at)
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)
        ON CONFLICT (release_intent_id, destination_name, name)
        DO UPDATE SET
            release_id = EXCLUDED.release_id,
            status = EXCLUDED.status,
            detail = EXCLUDED.detail,
            reported_by = EXCLUDED.reported_by,
            observed_at = EXCLUDED.observed_at,
            updated_at = now()
        "#,
        )
        .bind(release_intent_id)
        .bind(release_id)
        .bind(organisation)
        .bind(project)
        .bind(&signal.destination_name)
        .bind(&signal.environment)
        .bind(&signal.name)
        .bind(&signal.status)
        .bind(&signal.detail)
        .bind(&signal.reported_by)
        .bind(signal.observed_at)
        .execute(&self.0)
        .await
        .context("report release signal")?;

        Ok(())
    }

    async fn list_for_intent(
        &self,
        release_intent_id: Uuid,
    ) -> Result<Vec<SignalRecord>, ReleaseSignalsError> {
        let rows = sqlx::query(
            r#"
        SELECT name, status, detail, destination_name, environment,
               reported_by, observed_at
        FROM release_signals
        WHERE release_intent_id = $1
        ORDER BY observed_at DESC, name ASC
        "#,
        )
        .bind(release_intent_id)
        .fetch_all(&self.0)
        .await
        .context("list release signals")?;

        Ok(rows
            .into_iter()
            .map(|r| SignalRecord {
                name: r.get("name"),
                status: r.get("status"),
                detail: r.get("detail"),
                destination_name: r.get("destination_name"),
                environment: r.get("environment"),
                reported_by: r.get("reported_by"),
                observed_at: r.get("observed_at"),
            })
            .collect())
    }
}
