mod error;
mod postgres;

pub use error::ReleaseHealthError;
pub use postgres::PgReleaseHealth;

use std::{borrow::Cow, sync::Arc};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde_json::Value;
use uuid::Uuid;

pub struct HealthTarget<'a> {
    pub release_intent_id: Uuid,
    pub release_id: Uuid,
    pub destination_name: &'a str,
    pub environment: &'a str,
    pub organisation: &'a str,
    pub project: &'a str,
}

pub struct Observation {
    pub json: Value,
    pub status: &'static str,
    pub message: Cow<'static, str>,
    pub observed_at: DateTime<Utc>,
}

pub struct HealthObservationRow {
    pub destination_name: String,
    pub environment: String,
    pub observation: Value,
    pub status: String,
    pub message: String,
    pub observed_at: DateTime<Utc>,
}

#[async_trait]
pub trait ReleaseHealthRepository: Send + Sync {
    async fn upsert_observation(
        &self,
        target: &HealthTarget<'_>,
        observation: &Observation,
    ) -> Result<(), ReleaseHealthError>;

    async fn get_observations_for_intent(
        &self,
        release_intent_id: Uuid,
    ) -> Result<Vec<HealthObservationRow>, ReleaseHealthError>;
}

#[derive(Clone)]
pub struct ReleaseHealth(Arc<dyn ReleaseHealthRepository>);

impl ReleaseHealth {
    pub fn new(repository: impl ReleaseHealthRepository + 'static) -> Self {
        Self(Arc::new(repository))
    }

    pub async fn upsert_observation(
        &self,
        target: &HealthTarget<'_>,
        observation: &Observation,
    ) -> Result<(), ReleaseHealthError> {
        self.0.upsert_observation(target, observation).await
    }

    pub async fn get_observations_for_intent(
        &self,
        release_intent_id: Uuid,
    ) -> Result<Vec<HealthObservationRow>, ReleaseHealthError> {
        self.0.get_observations_for_intent(release_intent_id).await
    }
}
