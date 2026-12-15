mod connect;

use forest_domain::{
    identity::Actor,
    releases::projection_settings::{Overrides, Snapshot, Values},
};
use forest_infrastructure::{
    ports::projection_settings_wake::SettingsWake, runtime::platform_only::PlatformOnly,
};
use forest_persistence::repositories::projection_settings::{ChangeError, ProjectionSettings};

#[derive(Clone)]
pub struct SetProjectionSettings {
    settings: ProjectionSettings,
    wake: SettingsWake,
    overrides: Overrides,
    auth: PlatformOnly,
}

impl SetProjectionSettings {
    pub fn new(
        settings: ProjectionSettings,
        wake: SettingsWake,
        overrides: Overrides,
        auth: PlatformOnly,
    ) -> Self {
        Self {
            settings,
            wake,
            overrides,
            auth,
        }
    }

    pub async fn handle(
        &self,
        expected_revision: i64,
        values: Values,
        reason: &str,
        actor: &Actor,
        request_id: Option<String>,
    ) -> Result<Snapshot, ChangeError> {
        let snapshot = self
            .settings
            .change(expected_revision, values, reason, actor, request_id)
            .await?;
        if snapshot.revision != expected_revision {
            self.wake.wake().await;
        }
        Ok(snapshot)
    }
}
