use anyhow::Context;
use forest_features::queries::{
    download_binary::DownloadBinaryStream, get_component_files::ComponentFilesStream,
    list_org_tools::ListOrgToolsStream,
};
use forest_grpc_interface::{registry_service_server::RegistryService, *};
use futures::StreamExt;
use uuid::Uuid;

use crate::{
    actor::Actor,
    grpc::authorize::{self, OrgRole},
    services::{component_aggregate::ComponentServiceState, oauth_apps::SCOPE_COMPONENTS_PUBLISH},
    state::{RegistryFeatures, State},
};

pub struct RegistryServer {
    pub state: State,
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
        let actor = authorize::extract_actor(&request)?;
        let request = request.into_inner();
        authorize::require_org_access(
            &self.state.db,
            &actor,
            &request.organisation,
            OrgRole::Member,
        )
        .await?;
        require_component_publish_scope(&actor)?;

        let upload_id = self
            .state
            .component_service()
            .begin_upload(&request.organisation, &request.name, &request.version)
            .await
            .inspect_err(|e| tracing::warn!("failed to begin upload: {e:#}"))
            .map_err(|e| tonic::Status::internal(e.to_string()))?;

        Ok(tonic::Response::new(BeginUploadResponse {
            upload_context: upload_id.to_string(),
        }))
    }

    async fn upload_file(
        &self,
        request: tonic::Request<UploadFileRequest>,
    ) -> std::result::Result<tonic::Response<UploadFileResponse>, tonic::Status> {
        let actor = authorize::extract_actor(&request)?;
        let request = request.into_inner();

        let upload_id: Uuid = request
            .upload_context
            .parse()
            .context("invalid upload_context UUID")
            .map_err(|e| tonic::Status::invalid_argument(e.to_string()))?;

        authorize_upload(&self.state, &actor, upload_id).await?;

        self.state
            .component_service()
            .upload_file(upload_id, &request.file_path, &request.file_content)
            .await
            .inspect_err(|e| tracing::warn!("failed to upload file: {e:#}"))
            .map_err(|e| tonic::Status::internal(e.to_string()))?;

        Ok(tonic::Response::new(UploadFileResponse {}))
    }

    async fn unpublish_version(
        &self,
        request: tonic::Request<UnpublishVersionRequest>,
    ) -> std::result::Result<tonic::Response<UnpublishVersionResponse>, tonic::Status> {
        let actor = authorize::extract_actor(&request)?;
        let request = request.into_inner();
        authorize::require_org_access(
            &self.state.db,
            &actor,
            &request.organisation,
            OrgRole::Member,
        )
        .await?;
        require_component_publish_scope(&actor)?;

        let reason = if request.reason.is_empty() {
            None
        } else {
            Some(request.reason.as_str())
        };

        let unpublished = self
            .state
            .component_service()
            .unpublish_version(
                &request.organisation,
                &request.name,
                &request.version,
                &format!("{:?}", actor),
                reason,
            )
            .await
            .inspect_err(|e| tracing::warn!("failed to unpublish version: {e:#}"))
            .map_err(|e| tonic::Status::internal(e.to_string()))?;

        Ok(tonic::Response::new(UnpublishVersionResponse {
            unpublished,
        }))
    }

    async fn abort_upload(
        &self,
        request: tonic::Request<AbortUploadRequest>,
    ) -> std::result::Result<tonic::Response<AbortUploadResponse>, tonic::Status> {
        let actor = authorize::extract_actor(&request)?;
        let request = request.into_inner();

        let upload_id: Uuid = request
            .upload_context
            .parse()
            .context("invalid upload_context UUID")
            .map_err(|e| tonic::Status::invalid_argument(e.to_string()))?;

        if let Ok(()) = authorize_upload(&self.state, &actor, upload_id).await {
            self.state
                .component_service()
                .abort_upload(upload_id, &request.reason)
                .await
                .inspect_err(|e| tracing::warn!("failed to abort upload: {e:#}"))
                .map_err(|e| tonic::Status::internal(e.to_string()))?;
        }

        Ok(tonic::Response::new(AbortUploadResponse {}))
    }

    async fn commit_upload(
        &self,
        request: tonic::Request<CommitUploadRequest>,
    ) -> std::result::Result<tonic::Response<CommitUploadResponse>, tonic::Status> {
        let actor = authorize::extract_actor(&request)?;
        let request = request.into_inner();

        let upload_id: Uuid = request
            .upload_context
            .parse()
            .context("invalid upload_context UUID")
            .map_err(|e| tonic::Status::invalid_argument(e.to_string()))?;

        authorize_upload(&self.state, &actor, upload_id).await?;

        self.state
            .component_service()
            .commit_upload(upload_id)
            .await
            .inspect_err(|e| tracing::warn!("failed to commit upload: {e:#}"))
            .map_err(|e| tonic::Status::internal(e.to_string()))?;

        Ok(tonic::Response::new(CommitUploadResponse {}))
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
        let actor = authorize::extract_actor(&request)?;
        let mut stream = request.into_inner();

        let first = stream
            .next()
            .await
            .ok_or_else(|| tonic::Status::invalid_argument("empty stream"))?
            .map_err(|e| tonic::Status::internal(e.to_string()))?;

        let metadata = match first.msg {
            Some(upload_binary_request::Msg::Metadata(m)) => m,
            _ => {
                return Err(tonic::Status::invalid_argument(
                    "first message must be metadata",
                ));
            }
        };

        let upload_id: Uuid = metadata
            .upload_context
            .parse()
            .map_err(|_| tonic::Status::invalid_argument("invalid upload_context UUID"))?;

        authorize_upload(&self.state, &actor, upload_id).await?;

        let mut binary_content = Vec::new();
        while let Some(msg) = stream.next().await {
            let msg = msg.map_err(|e| tonic::Status::internal(e.to_string()))?;
            match msg.msg {
                Some(upload_binary_request::Msg::Chunk(chunk)) => {
                    binary_content.extend_from_slice(&chunk);
                    if binary_content.len() > MAX_BINARY_UPLOAD_SIZE {
                        return Err(tonic::Status::invalid_argument(format!(
                            "binary exceeds maximum size of {} bytes",
                            MAX_BINARY_UPLOAD_SIZE
                        )));
                    }
                }
                _ => {
                    return Err(tonic::Status::invalid_argument(
                        "expected chunk after metadata",
                    ));
                }
            }
        }

        use sha2::{Digest, Sha256};
        let actual_sha256 = hex::encode(Sha256::digest(&binary_content));
        if actual_sha256 != metadata.sha256 {
            return Err(tonic::Status::invalid_argument(format!(
                "sha256 mismatch: expected {}, got {}",
                metadata.sha256, actual_sha256
            )));
        }

        let size_bytes = self
            .state
            .component_service()
            .upload_binary(
                upload_id,
                &metadata.os,
                &metadata.arch,
                &metadata.sha256,
                &binary_content,
            )
            .await
            .map_err(|e| tonic::Status::internal(e.to_string()))?;

        Ok(tonic::Response::new(UploadBinaryResponse { size_bytes }))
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
        let actor = authorize::extract_actor(&request)?;
        let req = request.into_inner();

        let upload_id: Uuid = req
            .upload_context
            .parse()
            .map_err(|_| tonic::Status::invalid_argument("invalid upload_context UUID"))?;

        authorize_upload(&self.state, &actor, upload_id).await?;

        self.state
            .component_service()
            .publish_manifest(upload_id, &req.manifest_json)
            .await
            .map_err(|e| tonic::Status::internal(e.to_string()))?;

        Ok(tonic::Response::new(PublishManifestResponse {}))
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

const MAX_BINARY_UPLOAD_SIZE: usize = 500 * 1024 * 1024;

async fn authorize_upload(
    state: &State,
    actor: &crate::actor::Actor,
    upload_id: Uuid,
) -> Result<(), tonic::Status> {
    let org: String = sqlx::query_scalar(
        "SELECT organisation FROM component_staging WHERE id = $1 AND status = 'staged'",
    )
    .bind(upload_id)
    .fetch_optional(&state.db)
    .await
    .map_err(|e| tonic::Status::internal(format!("failed to resolve upload: {e}")))?
    .ok_or_else(|| tonic::Status::not_found("upload not found or already committed"))?;

    authorize::require_org_access(&state.db, actor, &org, OrgRole::Member).await?;
    require_component_publish_scope(actor)?;
    Ok(())
}

fn require_component_publish_scope(actor: &Actor) -> Result<(), tonic::Status> {
    if let Actor::App {
        scopes: Some(scopes),
        ..
    } = actor
        && !scopes.iter().any(|scope| scope == SCOPE_COMPONENTS_PUBLISH)
    {
        return Err(tonic::Status::permission_denied(format!(
            "token lacks the {SCOPE_COMPONENTS_PUBLISH} scope"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod component_publish_scope_tests {
    use super::{Actor, SCOPE_COMPONENTS_PUBLISH, require_component_publish_scope};
    use uuid::Uuid;

    fn app(scopes: Option<Vec<&str>>) -> Actor {
        Actor::App {
            app_id: Uuid::now_v7(),
            organisation_id: Uuid::now_v7(),
            scopes: scopes.map(|s| s.into_iter().map(str::to_owned).collect()),
        }
    }

    #[test]
    fn a_client_token_without_the_publish_grant_cannot_change_the_registry() {
        let err = require_component_publish_scope(&app(Some(vec!["directory:read"]))).unwrap_err();
        assert_eq!(err.code(), tonic::Code::PermissionDenied);
    }

    #[test]
    fn a_client_token_with_no_scopes_at_all_cannot_change_the_registry() {
        assert!(require_component_publish_scope(&app(Some(vec![]))).is_err());
    }

    #[test]
    fn a_client_token_with_the_publish_grant_can() {
        assert!(
            require_component_publish_scope(&app(Some(vec![
                "directory:read",
                SCOPE_COMPONENTS_PUBLISH
            ])))
            .is_ok()
        );
    }

    #[test]
    fn a_legacy_app_token_keeps_its_access() {
        assert!(require_component_publish_scope(&app(None)).is_ok());
    }
}
