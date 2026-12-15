//! The projection-settings features, built from `State`.

use forest_features::{GetProjectionSettings, SetProjectionSettings};
use forest_infrastructure::{
    ports::projection_settings_wake::{NatsSettingsWake, SettingsWake},
    runtime::platform_only::PlatformOnly,
};
use forest_persistence::repositories::projection_settings::{
    PgProjectionSettings, ProjectionSettings,
};
use forest_release_intents_proto::forest::v1 as connect_wire;

use super::State;

pub(crate) const PROJECTION_SETTINGS_AUTH: PlatformOnly = PlatformOnly::new(
    &[
        connect_wire::PROJECTION_SETTINGS_SERVICE_GET_PROJECTION_SETTINGS_SPEC.procedure,
        connect_wire::PROJECTION_SETTINGS_SERVICE_SET_PROJECTION_SETTINGS_SPEC.procedure,
    ],
    "projection settings require the platform service account",
);

#[derive(Clone)]
pub(crate) struct ProjectionSettingsFeatures {
    pub(crate) get: GetProjectionSettings,
    pub(crate) set: SetProjectionSettings,
}

pub(crate) trait ProjectionSettingsFeaturesState {
    fn projection_settings_features(&self) -> ProjectionSettingsFeatures;
}

impl ProjectionSettingsFeaturesState for State {
    fn projection_settings_features(&self) -> ProjectionSettingsFeatures {
        let settings = ProjectionSettings::new(PgProjectionSettings::new(self.event_store.clone()));
        let overrides = self.projections.overrides();
        ProjectionSettingsFeatures {
            get: GetProjectionSettings::new(settings.clone(), overrides, PROJECTION_SETTINGS_AUTH),
            set: SetProjectionSettings::new(
                settings,
                SettingsWake::new(NatsSettingsWake::new(
                    self.nats.clone(),
                    &self.config.external_host,
                )),
                overrides,
                PROJECTION_SETTINGS_AUTH,
            ),
        }
    }
}
