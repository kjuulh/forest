use forest_features::{ListSignals, ReportSignal};
use forest_infrastructure::{
    ports::release_signal_notify::{NatsReleaseSignalNotify, ReleaseSignalNotify},
    runtime::authorize::Authorizer,
};
use forest_persistence::repositories::release_signals::{PgReleaseSignals, ReleaseSignals};

use crate::grpc::authorize::ServerAuthorizer;

use super::State;

#[derive(Clone)]
pub(crate) struct ReleaseSignalFeatures {
    pub report: ReportSignal,
    pub list: ListSignals,
}

pub(crate) trait ReleaseSignalFeaturesState {
    /// The store, for the coordinator's gate check.
    fn release_signals(&self) -> ReleaseSignals;

    /// The report use case, for the release path, which reports signals without an RPC.
    fn report_signal(&self) -> ReportSignal;

    fn release_signal_features(&self) -> ReleaseSignalFeatures;
}

impl ReleaseSignalFeaturesState for State {
    fn release_signals(&self) -> ReleaseSignals {
        ReleaseSignals::new(PgReleaseSignals::new(self.db.clone()))
    }

    fn report_signal(&self) -> ReportSignal {
        ReportSignal::new(
            self.release_signals(),
            ReleaseSignalNotify::new(NatsReleaseSignalNotify::new(self.nats.clone())),
            Authorizer::new(ServerAuthorizer::new(self.db.clone())),
        )
    }

    fn release_signal_features(&self) -> ReleaseSignalFeatures {
        ReleaseSignalFeatures {
            report: self.report_signal(),
            list: ListSignals::new(
                self.release_signals(),
                Authorizer::new(ServerAuthorizer::new(self.db.clone())),
            ),
        }
    }
}
