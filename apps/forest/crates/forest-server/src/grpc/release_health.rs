use forest_grpc_interface::{
    GetReleaseHealthRequest, GetReleaseHealthResponse, ReleaseHealthEvent, ReportHealthRequest,
    ReportHealthResponse, WatchReleaseHealthRequest,
    release_health_service_server::ReleaseHealthService,
};
use tokio_stream::wrappers::ReceiverStream;
use tonic::{Request, Response, Status};

use crate::state::ReleaseHealthFeatures;

pub(crate) struct ReleaseHealthServer {
    pub features: ReleaseHealthFeatures,
}

#[async_trait::async_trait]
impl ReleaseHealthService for ReleaseHealthServer {
    async fn report_health(
        &self,
        request: Request<ReportHealthRequest>,
    ) -> Result<Response<ReportHealthResponse>, Status> {
        self.features.report.grpc(request).await
    }

    async fn get_release_health(
        &self,
        request: Request<GetReleaseHealthRequest>,
    ) -> Result<Response<GetReleaseHealthResponse>, Status> {
        self.features.get.grpc(request).await
    }

    type WatchReleaseHealthStream = ReceiverStream<Result<ReleaseHealthEvent, Status>>;

    async fn watch_release_health(
        &self,
        request: Request<WatchReleaseHealthRequest>,
    ) -> Result<Response<Self::WatchReleaseHealthStream>, Status> {
        self.features.watch.grpc(request).await
    }
}
