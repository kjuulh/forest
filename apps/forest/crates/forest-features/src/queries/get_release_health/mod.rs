mod grpc;

use forest_domain::release_health::aggregate_status;
use forest_infrastructure::runtime::authorize::Authorizer;
use forest_persistence::repositories::release_health::{
    HealthObservationRow, ReleaseHealth, ReleaseHealthError,
};
use uuid::Uuid;

#[derive(Clone)]
pub struct GetReleaseHealth {
    health: ReleaseHealth,
    auth: Authorizer,
}

impl GetReleaseHealth {
    pub fn new(health: ReleaseHealth, auth: Authorizer) -> Self {
        Self { health, auth }
    }

    pub async fn handle(
        &self,
        release_intent_id: Uuid,
    ) -> Result<(Vec<HealthObservationRow>, &'static str), ReleaseHealthError> {
        let rows = self
            .health
            .get_observations_for_intent(release_intent_id)
            .await?;
        let status = aggregate_status(rows.iter().map(|row| row.status.as_str()));
        Ok((rows, status))
    }
}
