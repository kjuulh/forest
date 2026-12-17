use anyhow::Context;
use async_trait::async_trait;
use sqlx::{PgPool, Row};
use uuid::Uuid;

use super::{
    HealthObservationRow, HealthTarget, Observation, ReleaseHealthError, ReleaseHealthRepository,
};

pub struct PgReleaseHealth(PgPool);

impl PgReleaseHealth {
    pub fn new(db: PgPool) -> Self {
        Self(db)
    }
}

#[async_trait]
impl ReleaseHealthRepository for PgReleaseHealth {
    async fn upsert_observation(
        &self,
        target: &HealthTarget<'_>,
        observation: &Observation,
    ) -> Result<(), ReleaseHealthError> {
        sqlx::query(
            r#"
        INSERT INTO release_health_observations
            (release_intent_id, release_id, destination_name, environment,
             organisation, project, observation, status, message, observed_at)
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)
        ON CONFLICT (release_intent_id, destination_name)
        DO UPDATE SET
            release_id = EXCLUDED.release_id,
            observation = EXCLUDED.observation,
            status = EXCLUDED.status,
            message = EXCLUDED.message,
            observed_at = EXCLUDED.observed_at,
            updated_at = now()
        "#,
        )
        .bind(target.release_intent_id)
        .bind(target.release_id)
        .bind(target.destination_name)
        .bind(target.environment)
        .bind(target.organisation)
        .bind(target.project)
        .bind(&observation.json)
        .bind(observation.status)
        .bind(observation.message.as_ref())
        .bind(observation.observed_at)
        .execute(&self.0)
        .await
        .context("upsert health observation")?;

        Ok(())
    }

    async fn get_observations_for_intent(
        &self,
        release_intent_id: Uuid,
    ) -> Result<Vec<HealthObservationRow>, ReleaseHealthError> {
        let rows = sqlx::query(
            r#"
        SELECT destination_name, environment, observation, status, message, observed_at
        FROM release_health_observations
        WHERE release_intent_id = $1
        ORDER BY destination_name
        "#,
        )
        .bind(release_intent_id)
        .fetch_all(&self.0)
        .await
        .context("get health observations")?;

        Ok(rows
            .into_iter()
            .map(|row| HealthObservationRow {
                destination_name: row.get("destination_name"),
                environment: row.get("environment"),
                observation: row.get("observation"),
                status: row.get("status"),
                message: row.get("message"),
                observed_at: row.get("observed_at"),
            })
            .collect())
    }
}
