use forest_grpc_interface::{app_service_server::AppService, *};
use tonic::{Request, Response, Status};

use crate::state::AppFeatures;

pub(crate) struct AppsServer {
    pub features: AppFeatures,
}

#[tonic::async_trait]
impl AppService for AppsServer {
    async fn create_app(
        &self,
        request: Request<CreateAppRequest>,
    ) -> Result<Response<CreateAppResponse>, Status> {
        self.features.create.grpc(request).await
    }

    async fn get_app(
        &self,
        request: Request<GetAppRequest>,
    ) -> Result<Response<GetAppResponse>, Status> {
        self.features.get.grpc(request).await
    }

    async fn list_apps(
        &self,
        request: Request<ListAppsRequest>,
    ) -> Result<Response<ListAppsResponse>, Status> {
        self.features.list.grpc(request).await
    }

    async fn delete_app(
        &self,
        request: Request<DeleteAppRequest>,
    ) -> Result<Response<DeleteAppResponse>, Status> {
        self.features.delete.grpc(request).await
    }

    async fn suspend_app(
        &self,
        request: Request<SuspendAppRequest>,
    ) -> Result<Response<SuspendAppResponse>, Status> {
        self.features.suspend.grpc(request).await
    }

    async fn create_app_token(
        &self,
        request: Request<CreateAppTokenRequest>,
    ) -> Result<Response<CreateAppTokenResponse>, Status> {
        self.features.create_token.grpc(request).await
    }

    async fn list_app_tokens(
        &self,
        request: Request<ListAppTokensRequest>,
    ) -> Result<Response<ListAppTokensResponse>, Status> {
        self.features.list_tokens.grpc(request).await
    }

    async fn revoke_app_token(
        &self,
        request: Request<RevokeAppTokenRequest>,
    ) -> Result<Response<RevokeAppTokenResponse>, Status> {
        self.features.revoke_token.grpc(request).await
    }
}
