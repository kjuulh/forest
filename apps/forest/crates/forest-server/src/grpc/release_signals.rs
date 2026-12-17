use forest_grpc_interface::{
    ListSignalsRequest, ListSignalsResponse, ReportSignalRequest, ReportSignalResponse,
    signal_service_server::SignalService,
};
use tonic::{Request, Response, Status};

use crate::state::ReleaseSignalFeatures;

pub struct SignalServer {
    pub features: ReleaseSignalFeatures,
}

#[tonic::async_trait]
impl SignalService for SignalServer {
    async fn report_signal(
        &self,
        request: Request<ReportSignalRequest>,
    ) -> Result<Response<ReportSignalResponse>, Status> {
        self.features.report.grpc(request).await
    }

    async fn list_signals(
        &self,
        request: Request<ListSignalsRequest>,
    ) -> Result<Response<ListSignalsResponse>, Status> {
        self.features.list.grpc(request).await
    }
}
