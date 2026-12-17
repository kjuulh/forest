use forest_features::{GetReleaseHealth, RecordReleaseHealth, ReportHealth, WatchReleaseHealth};
use forest_infrastructure::{
    ports::release_health_events::ReleaseHealthEvents, runtime::authorize::Authorizer,
};

use crate::grpc::authorize::ServerAuthorizer;

use super::State;

pub(crate) struct ReleaseHealthFeatures {
    pub report: ReportHealth,
    pub get: GetReleaseHealth,
    pub watch: WatchReleaseHealth,
}

pub(crate) trait ReleaseHealthState {
    fn release_health_features(&self) -> ReleaseHealthFeatures;
    fn record_release_health(&self) -> RecordReleaseHealth;
}

impl ReleaseHealthState for State {
    fn release_health_features(&self) -> ReleaseHealthFeatures {
        let auth = Authorizer::new(ServerAuthorizer::new(self.db.clone()));
        ReleaseHealthFeatures {
            report: ReportHealth::new(self.record_release_health(), auth.clone()),
            get: GetReleaseHealth::new(self.release_health.clone(), auth.clone()),
            watch: WatchReleaseHealth::new(ReleaseHealthEvents::new(self.nats.clone()), auth),
        }
    }

    fn record_release_health(&self) -> RecordReleaseHealth {
        RecordReleaseHealth::new(
            self.release_health.clone(),
            ReleaseHealthEvents::new(self.nats.clone()),
        )
    }
}
