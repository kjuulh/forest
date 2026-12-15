mod connect;

use forest_domain::releases::projection_settings::{Overrides, Snapshot};
use forest_infrastructure::runtime::platform_only::PlatformOnly;
use forest_persistence::repositories::projection_settings::ProjectionSettings;

#[derive(Clone)]
pub struct GetProjectionSettings {
    settings: ProjectionSettings,
    overrides: Overrides,
    auth: PlatformOnly,
}

impl GetProjectionSettings {
    pub fn new(settings: ProjectionSettings, overrides: Overrides, auth: PlatformOnly) -> Self {
        Self {
            settings,
            overrides,
            auth,
        }
    }

    pub async fn handle(&self) -> anyhow::Result<Snapshot> {
        self.settings.load().await
    }
}
