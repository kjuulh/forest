use forest_grpc_interface::{self as pb, destination_service_server::DestinationService};
use tonic::{Request, Response, Status};

use crate::state::DestinationFeatures;

pub(crate) struct DestinationServer {
    pub features: DestinationFeatures,
}

#[async_trait::async_trait]
impl DestinationService for DestinationServer {
    async fn create_destination(
        &self,
        request: Request<pb::CreateDestinationRequest>,
    ) -> Result<Response<pb::CreateDestinationResponse>, Status> {
        self.features.create.grpc(request).await
    }

    async fn update_destination(
        &self,
        request: Request<pb::UpdateDestinationRequest>,
    ) -> Result<Response<pb::UpdateDestinationResponse>, Status> {
        self.features.update.grpc(request).await
    }

    async fn delete_destination(
        &self,
        request: Request<pb::DeleteDestinationRequest>,
    ) -> Result<Response<pb::DeleteDestinationResponse>, Status> {
        self.features.delete.grpc(request).await
    }

    async fn list_destination_types(
        &self,
        request: Request<pb::ListDestinationTypesRequest>,
    ) -> Result<Response<pb::ListDestinationTypesResponse>, Status> {
        self.features.list_types.grpc(request).await
    }

    async fn reveal_destination_metadata(
        &self,
        request: Request<pb::RevealDestinationMetadataRequest>,
    ) -> Result<Response<pb::RevealDestinationMetadataResponse>, Status> {
        self.features.reveal.grpc(request).await
    }

    async fn move_destination_metadata_to_secret(
        &self,
        request: Request<pb::MoveDestinationMetadataToSecretRequest>,
    ) -> Result<Response<pb::MoveDestinationMetadataToSecretResponse>, Status> {
        self.features.move_to_secret.grpc(request).await
    }

    async fn get_destinations(
        &self,
        request: Request<pb::GetDestinationsRequest>,
    ) -> Result<Response<pb::GetDestinationsResponse>, Status> {
        self.features.get.grpc(request).await
    }
}
