use crate::state::RegistryFeatures;
use forest_features::queries::{
    download_binary::DownloadBinaryStream, get_component_files::ComponentFilesStream,
    list_org_tools::ListOrgToolsStream,
};
use forest_grpc_interface::{registry_service_server::RegistryService, *};

pub struct RegistryServer {
    pub(crate) features: RegistryFeatures,
}

#[async_trait::async_trait]
impl RegistryService for RegistryServer {
    async fn get_components(
        &self,
        request: tonic::Request<GetComponentsRequest>,
    ) -> std::result::Result<tonic::Response<GetComponentsResponse>, tonic::Status> {
        self.features.get_components.grpc(request).await
    }

    async fn get_component(
        &self,
        request: tonic::Request<GetComponentRequest>,
    ) -> std::result::Result<tonic::Response<GetComponentResponse>, tonic::Status> {
        self.features.get_component.grpc(request).await
    }

    async fn get_component_version(
        &self,
        request: tonic::Request<GetComponentVersionRequest>,
    ) -> std::result::Result<tonic::Response<GetComponentVersionResponse>, tonic::Status> {
        self.features.get_component_version.grpc(request).await
    }

    async fn begin_upload(
        &self,
        request: tonic::Request<BeginUploadRequest>,
    ) -> std::result::Result<tonic::Response<BeginUploadResponse>, tonic::Status> {
        self.features.begin_upload.grpc(request).await
    }

    async fn upload_file(
        &self,
        request: tonic::Request<UploadFileRequest>,
    ) -> std::result::Result<tonic::Response<UploadFileResponse>, tonic::Status> {
        self.features.upload_file.grpc(request).await
    }

    async fn unpublish_version(
        &self,
        request: tonic::Request<UnpublishVersionRequest>,
    ) -> std::result::Result<tonic::Response<UnpublishVersionResponse>, tonic::Status> {
        self.features.unpublish_version.grpc(request).await
    }

    async fn abort_upload(
        &self,
        request: tonic::Request<AbortUploadRequest>,
    ) -> std::result::Result<tonic::Response<AbortUploadResponse>, tonic::Status> {
        self.features.abort_upload.grpc(request).await
    }

    async fn commit_upload(
        &self,
        request: tonic::Request<CommitUploadRequest>,
    ) -> std::result::Result<tonic::Response<CommitUploadResponse>, tonic::Status> {
        self.features.commit_upload.grpc(request).await
    }

    type GetComponentFilesStream = ComponentFilesStream;
    async fn get_component_files(
        &self,
        request: tonic::Request<GetComponentFilesRequest>,
    ) -> std::result::Result<tonic::Response<Self::GetComponentFilesStream>, tonic::Status> {
        self.features.get_component_files.grpc(request).await
    }

    async fn upload_binary(
        &self,
        request: tonic::Request<tonic::Streaming<UploadBinaryRequest>>,
    ) -> std::result::Result<tonic::Response<UploadBinaryResponse>, tonic::Status> {
        self.features.upload_binary.grpc(request).await
    }

    type DownloadBinaryStream = DownloadBinaryStream;

    async fn download_binary(
        &self,
        request: tonic::Request<DownloadBinaryRequest>,
    ) -> std::result::Result<tonic::Response<Self::DownloadBinaryStream>, tonic::Status> {
        self.features.download_binary.grpc(request).await
    }

    async fn publish_manifest(
        &self,
        request: tonic::Request<PublishManifestRequest>,
    ) -> std::result::Result<tonic::Response<PublishManifestResponse>, tonic::Status> {
        self.features.publish_manifest.grpc(request).await
    }

    async fn get_component_manifest(
        &self,
        request: tonic::Request<GetComponentManifestRequest>,
    ) -> std::result::Result<tonic::Response<GetComponentManifestResponse>, tonic::Status> {
        self.features.get_component_manifest.grpc(request).await
    }

    async fn list_component_versions(
        &self,
        request: tonic::Request<ListComponentVersionsRequest>,
    ) -> std::result::Result<tonic::Response<ListComponentVersionsResponse>, tonic::Status> {
        self.features.list_component_versions.grpc(request).await
    }

    type ListOrgToolsStream = ListOrgToolsStream;

    async fn list_org_tools(
        &self,
        request: tonic::Request<ListOrgToolsRequest>,
    ) -> std::result::Result<tonic::Response<Self::ListOrgToolsStream>, tonic::Status> {
        self.features.list_org_tools.grpc(request).await
    }

    async fn search_components(
        &self,
        request: tonic::Request<SearchComponentsRequest>,
    ) -> std::result::Result<tonic::Response<SearchComponentsResponse>, tonic::Status> {
        self.features.search_components.grpc(request).await
    }

    async fn get_component_detail(
        &self,
        request: tonic::Request<GetComponentDetailRequest>,
    ) -> std::result::Result<tonic::Response<GetComponentDetailResponse>, tonic::Status> {
        self.features.get_component_detail.grpc(request).await
    }

    async fn search_public_components(
        &self,
        request: tonic::Request<SearchPublicComponentsRequest>,
    ) -> std::result::Result<tonic::Response<SearchPublicComponentsResponse>, tonic::Status> {
        self.features.search_public_components.grpc(request).await
    }

    async fn get_public_component_detail(
        &self,
        request: tonic::Request<GetPublicComponentDetailRequest>,
    ) -> std::result::Result<tonic::Response<GetPublicComponentDetailResponse>, tonic::Status> {
        self.features
            .get_public_component_detail
            .grpc(request)
            .await
    }

    async fn get_public_component_manifest(
        &self,
        request: tonic::Request<GetPublicComponentManifestRequest>,
    ) -> std::result::Result<tonic::Response<GetPublicComponentManifestResponse>, tonic::Status>
    {
        self.features
            .get_public_component_manifest
            .grpc(request)
            .await
    }
}
