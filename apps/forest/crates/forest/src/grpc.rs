use std::{collections::HashMap, path::Path, sync::OnceLock};

use anyhow::Context;
use forest_grpc_interface::{
    artifact_service_client::ArtifactServiceClient,
    destination_service_client::DestinationServiceClient,
    environment_service_client::EnvironmentServiceClient, event_service_client::EventServiceClient,
    event_subscription_service_client::EventSubscriptionServiceClient,
    get_component_files_response::Msg, get_projects_request::Query,
    notification_service_client::NotificationServiceClient,
    o_auth_apps_service_client::OAuthAppsServiceClient,
    organisation_service_client::OrganisationServiceClient,
    policy_script_service_client::PolicyScriptServiceClient,
    policy_service_client::PolicyServiceClient, registry_service_client::RegistryServiceClient,
    release_pipeline_service_client::ReleasePipelineServiceClient,
    release_service_client::ReleaseServiceClient, secret_service_client::SecretServiceClient,
    terraform_state_service_client::TerraformStateServiceClient,
    trigger_service_client::TriggerServiceClient, users_service_client::UsersServiceClient, *,
};
use forest_models::{Destination, DestinationType, OrganisationName, ProjectName};
use futures::{SinkExt, Stream, TryStreamExt};
use tokio::{
    sync::{OnceCell, mpsc::Sender},
    task::JoinHandle,
};
use tokio_stream::wrappers::ReceiverStream;
use tonic::{
    Response,
    transport::{Channel, ClientTlsConfig},
};
use tower::ServiceBuilder;
use uuid::Uuid;

use crate::{
    grpc::interceptor::{AuthMiddleware, AuthMiddlewareLayer, AuthMiddlewareLayerState},
    models::{
        self, artifacts::ArtifactID, context::ArtifactContext,
        release_annotation::ReleaseAnnotation, source::Source,
    },
    state::State,
};

mod binary_download;
mod connect;
mod interceptor;
mod release_intents;
pub mod release_watch;

const DOWNLOAD_STREAM_WINDOW: u32 = 4 * 1024 * 1024;

const DOWNLOAD_CONNECTION_WINDOW: u32 = 32 * 1024 * 1024;

#[derive(Debug)]
pub struct StreamedBinary {
    pub temp_path: std::path::PathBuf,
    pub sha256_hex: String,
    pub size_bytes: u64,
}

pub struct BinaryRef<'a> {
    pub organisation: &'a str,
    pub name: &'a str,
    pub version: &'a str,
    pub os: &'a str,
    pub arch: &'a str,
}

fn grpc_err(status: tonic::Status) -> anyhow::Error {
    let msg = status.message();
    if !msg.is_empty() {
        return anyhow::anyhow!("{msg}");
    }
    let code = status.code();
    let hint: &str = match code {
        tonic::Code::Unauthenticated => "unauthenticated — run `forest auth login` and try again",
        tonic::Code::PermissionDenied => {
            "permission denied — your account may not be a member of this organisation"
        }
        tonic::Code::NotFound => "not found",
        tonic::Code::Unavailable => "registry unavailable — is the forest server running?",
        _ => "(no message body)",
    };
    anyhow::anyhow!("gRPC {code:?}: {hint}")
}

fn state_err(status: tonic::Status, organisation: &str) -> anyhow::Error {
    if status.code() == tonic::Code::PermissionDenied {
        return anyhow::anyhow!(
            "`forest state` requires the Admin role in organisation '{organisation}' \
             (terraform state holds secrets, so reads are admin-only too): {}",
            status.message()
        );
    }
    grpc_err(status)
}

#[derive(Clone)]
pub struct GrpcClient {
    host: String,
    auth_middleware_layer: AuthMiddlewareLayer,

    channel: OnceCell<Channel>,
    registry_client: OnceCell<RegistryServiceClient<AuthMiddleware<Channel>>>,
    artifact_client: OnceCell<ArtifactServiceClient<AuthMiddleware<Channel>>>,
    release_client: OnceCell<ReleaseServiceClient<AuthMiddleware<Channel>>>,
    destination_client: OnceCell<DestinationServiceClient<AuthMiddleware<Channel>>>,
    secret_client: OnceCell<SecretServiceClient<AuthMiddleware<Channel>>>,
    policy_script_client: OnceCell<PolicyScriptServiceClient<AuthMiddleware<Channel>>>,
    organisation_client: OnceCell<OrganisationServiceClient<AuthMiddleware<Channel>>>,
    oauth_apps_client: OnceCell<OAuthAppsServiceClient<AuthMiddleware<Channel>>>,
    users_client: OnceCell<UsersServiceClient<Channel>>,
    auth_users_client: OnceCell<UsersServiceClient<AuthMiddleware<Channel>>>,
    notification_client: OnceCell<NotificationServiceClient<AuthMiddleware<Channel>>>,
    environment_client: OnceCell<EnvironmentServiceClient<AuthMiddleware<Channel>>>,
    trigger_client: OnceCell<TriggerServiceClient<AuthMiddleware<Channel>>>,
    policy_client: OnceCell<PolicyServiceClient<AuthMiddleware<Channel>>>,
    release_pipeline_client: OnceCell<ReleasePipelineServiceClient<AuthMiddleware<Channel>>>,
    event_client: OnceCell<EventServiceClient<AuthMiddleware<Channel>>>,
    terraform_state_client: OnceCell<TerraformStateServiceClient<AuthMiddleware<Channel>>>,
    download_streams: std::sync::Arc<tokio::sync::Semaphore>,
}

impl GrpcClient {
    pub async fn get_component(
        &self,
        name: &str,
        organisation: &str,
    ) -> anyhow::Result<Option<Component>> {
        let mut client = self.registry_client().await?;

        let resp = client
            .get_component(GetComponentRequest {
                name: name.into(),
                organisation: organisation.into(),
            })
            .await
            .map_err(grpc_err)?;

        let resp = resp.into_inner();

        Ok(resp.component)
    }

    pub async fn get_component_version(
        &self,
        name: &str,
        organisation: &str,
        version: &str,
    ) -> anyhow::Result<Option<Component>> {
        let mut client = self.registry_client().await?;

        let resp = client
            .get_component_version(GetComponentVersionRequest {
                name: name.into(),
                organisation: organisation.into(),
                version: version.into(),
            })
            .await
            .map_err(grpc_err)?;

        let resp = resp.into_inner();

        Ok(resp.component)
    }

    #[tracing::instrument(skip(self), level = "trace")]
    pub async fn begin_upload(
        &self,
        name: &str,
        organisation: &str,
        version: &str,
    ) -> anyhow::Result<UploadContext> {
        let mut client = self.registry_client().await?;

        tracing::debug!("beginning upload");

        let res = client
            .begin_upload(BeginUploadRequest {
                name: name.into(),
                organisation: organisation.into(),
                version: version.into(),
            })
            .await
            .map_err(grpc_err)?;

        Ok(UploadContext {
            context_id: res.into_inner().upload_context.parse()?,
        })
    }

    #[tracing::instrument(skip(self, file_path, file_content), level = "trace")]
    pub async fn upload_file(
        &self,
        context: &UploadContext,
        file_path: &Path,
        file_content: &[u8],
    ) -> anyhow::Result<()> {
        let mut client = self.registry_client().await?;

        tracing::debug!("uploading file");

        client
            .upload_file(UploadFileRequest {
                upload_context: context.into(),
                file_path: file_path.to_string_lossy().to_string(),
                file_content: file_content.into(),
            })
            .await
            .map_err(grpc_err)?;

        Ok(())
    }

    #[tracing::instrument(skip(self), level = "trace")]
    pub async fn commit_upload(&self, context: &UploadContext) -> anyhow::Result<()> {
        let mut client = self.registry_client().await?;

        tracing::debug!("commit upload");

        client
            .commit_upload(CommitUploadRequest {
                upload_context: context.into(),
            })
            .await
            .map_err(grpc_err)?;

        Ok(())
    }

    pub async fn begin_component_upload(
        &self,
        organisation: &str,
        name: &str,
        version: &str,
    ) -> anyhow::Result<String> {
        let mut client = self.registry_client().await?;

        let res = client
            .begin_upload(BeginUploadRequest {
                name: name.into(),
                organisation: organisation.into(),
                version: version.into(),
            })
            .await
            .map_err(grpc_err)?;

        Ok(res.into_inner().upload_context)
    }

    pub async fn upload_component_binary(
        &self,
        upload_context: &str,
        os: &str,
        arch: &str,
        sha256: &str,
        binary_content: &[u8],
        progress_label: Option<&str>,
    ) -> anyhow::Result<()> {
        use futures::StreamExt as _;

        let mut client = self.registry_client().await?;

        let bar = progress_label.map(|l| crate::ui::bytes_bar(l, binary_content.len() as u64));
        let pb = bar.as_ref().and_then(|b| b.handle());

        let chunk_size = 1024 * 1024;
        let mut messages = vec![UploadBinaryRequest {
            msg: Some(forest_grpc_interface::upload_binary_request::Msg::Metadata(
                UploadBinaryMetadata {
                    upload_context: upload_context.into(),
                    os: os.into(),
                    arch: arch.into(),
                    sha256: sha256.into(),
                },
            )),
        }];

        for chunk in binary_content.chunks(chunk_size) {
            messages.push(UploadBinaryRequest {
                msg: Some(forest_grpc_interface::upload_binary_request::Msg::Chunk(
                    chunk.to_vec(),
                )),
            });
        }

        let stream = futures::stream::iter(messages).inspect(move |req| {
            if let (Some(pb), Some(forest_grpc_interface::upload_binary_request::Msg::Chunk(c))) =
                (&pb, &req.msg)
            {
                pb.inc(c.len() as u64);
            }
        });

        client.upload_binary(stream).await.map_err(grpc_err)?;

        if let Some(bar) = bar {
            bar.clear();
        }
        Ok(())
    }

    pub async fn publish_component_manifest(
        &self,
        upload_context: &str,
        manifest_json: &str,
    ) -> anyhow::Result<()> {
        let mut client = self.registry_client().await?;

        client
            .publish_manifest(PublishManifestRequest {
                upload_context: upload_context.into(),
                manifest_json: manifest_json.into(),
            })
            .await
            .map_err(grpc_err)?;

        Ok(())
    }

    pub async fn server_status(&self) -> anyhow::Result<GetStatusResponse> {
        let channel = self.auth_channel(self.channel().await?);
        let mut client =
            forest_grpc_interface::status_service_client::StatusServiceClient::new(channel);
        let res = client.status(GetStatusRequest {}).await.map_err(grpc_err)?;
        Ok(res.into_inner())
    }

    pub async fn get_component_manifest(
        &self,
        organisation: &str,
        name: &str,
        version: &str,
    ) -> anyhow::Result<String> {
        let mut client = self.registry_client().await?;

        let res = client
            .get_component_manifest(GetComponentManifestRequest {
                organisation: organisation.into(),
                name: name.into(),
                version: version.into(),
            })
            .await
            .map_err(grpc_err)?;

        Ok(res.into_inner().manifest_json)
    }

    pub async fn list_org_tools(&self, organisation: &str) -> anyhow::Result<Vec<OrgToolEntry>> {
        let mut client = self.registry_client().await?;
        let mut stream = client
            .list_org_tools(ListOrgToolsRequest {
                organisation: organisation.into(),
            })
            .await
            .map_err(grpc_err)?
            .into_inner();

        let mut out = Vec::new();
        while let Some(entry) = stream.message().await.map_err(grpc_err)? {
            out.push(entry);
        }
        Ok(out)
    }

    pub async fn download_component_binary_to_file(
        &self,
        binary: &BinaryRef<'_>,
        dest_dir: &Path,
        expected_sha256: Option<&str>,
        expected_size: Option<u64>,
        progress_label: Option<&str>,
    ) -> anyhow::Result<StreamedBinary> {
        let client = self.registry_client().await?;
        let open = |range: binary_download::RangeRequest| {
            let mut client = client.clone();
            let request = DownloadBinaryRequest {
                organisation: binary.organisation.into(),
                name: binary.name.into(),
                version: binary.version.into(),
                os: binary.os.into(),
                arch: binary.arch.into(),
                offset: range.offset,
                length: range.length,
                expected_sha256: range.expected_sha256.unwrap_or_default(),
            };
            async move {
                Ok(client
                    .download_binary(request)
                    .await
                    .map_err(grpc_err)?
                    .into_inner())
            }
        };

        binary_download::download_to_file(
            open,
            &self.download_streams,
            binary_download::Tuning::default(),
            dest_dir,
            expected_sha256,
            expected_size,
            progress_label,
        )
        .await
    }

    pub async fn upload_component_file(
        &self,
        upload_context: &str,
        file_path: &str,
        file_content: &[u8],
    ) -> anyhow::Result<()> {
        let mut client = self.registry_client().await?;

        client
            .upload_file(UploadFileRequest {
                upload_context: upload_context.into(),
                file_path: file_path.into(),
                file_content: file_content.into(),
            })
            .await
            .map_err(grpc_err)?;

        Ok(())
    }

    pub async fn list_component_versions(
        &self,
        organisation: &str,
        name: &str,
    ) -> anyhow::Result<Vec<forest_grpc_interface::ComponentVersionInfo>> {
        let mut client = self.registry_client().await?;

        let res = client
            .list_component_versions(ListComponentVersionsRequest {
                organisation: organisation.into(),
                name: name.into(),
            })
            .await
            .map_err(grpc_err)?;

        Ok(res.into_inner().versions)
    }

    pub async fn search_components(
        &self,
        query: &str,
        organisation: &str,
    ) -> anyhow::Result<Vec<ComponentSummary>> {
        let mut client = self.registry_client().await?;

        let res = client
            .search_components(SearchComponentsRequest {
                query: query.into(),
                organisation: organisation.into(),
                page: 0,
                page_size: 100,
            })
            .await
            .map_err(grpc_err)?;

        Ok(res.into_inner().components)
    }

    pub async fn get_component_detail(
        &self,
        organisation: &str,
        name: &str,
    ) -> anyhow::Result<GetComponentDetailResponse> {
        let mut client = self.registry_client().await?;
        let res = client
            .get_component_detail(GetComponentDetailRequest {
                organisation: organisation.into(),
                name: name.into(),
            })
            .await
            .map_err(grpc_err)?;
        Ok(res.into_inner())
    }

    pub async fn commit_component_upload(&self, upload_context: &str) -> anyhow::Result<()> {
        let mut client = self.registry_client().await?;

        client
            .commit_upload(CommitUploadRequest {
                upload_context: upload_context.into(),
            })
            .await
            .map_err(grpc_err)?;

        Ok(())
    }

    pub async fn unpublish_component_version(
        &self,
        organisation: &str,
        name: &str,
        version: &str,
        reason: &str,
    ) -> anyhow::Result<bool> {
        let mut client = self.registry_client().await?;

        let res = client
            .unpublish_version(UnpublishVersionRequest {
                organisation: organisation.into(),
                name: name.into(),
                version: version.into(),
                reason: reason.into(),
            })
            .await
            .map_err(grpc_err)?;

        Ok(res.into_inner().unpublished)
    }

    pub async fn abort_component_upload(
        &self,
        upload_context: &str,
        reason: &str,
    ) -> anyhow::Result<()> {
        let mut client = self.registry_client().await?;

        client
            .abort_upload(AbortUploadRequest {
                upload_context: upload_context.into(),
                reason: reason.into(),
            })
            .await
            .map_err(grpc_err)?;

        Ok(())
    }

    pub async fn begin_artifact_upload(&self) -> anyhow::Result<UploadFileHandle> {
        let mut client = self.artifact_client().await?;

        let resp = client
            .begin_upload_artifact(BeginUploadArtifactRequest {})
            .await
            .map_err(grpc_err)?;

        let resp = resp.into_inner();

        let (tx, rx) = tokio::sync::mpsc::channel::<UploadArtifactRequest>(10);

        let handle = tokio::spawn(async move {
            let stream_req = ReceiverStream::new(rx);
            client
                .upload_artifact(stream_req)
                .await
                .map_err(grpc_err)
                .context("upload artifact")
                .inspect_err(|e| tracing::error!("failed to upload file: {:?}", e))
        });

        Ok(UploadFileHandle {
            tx,
            handle,
            staging_id: resp.upload_id,
        })
    }

    #[tracing::instrument(skip(self, handle, file_content), level = "trace")]
    pub async fn upload_artifact_file(
        &self,
        handle: &UploadFileHandle,
        file_name: &str,
        file_content: &str,
        env: &str,
        destination: &str,
        category: &str,
    ) -> anyhow::Result<()> {
        tracing::info!(
            "uploading file: {} (category: {})",
            handle.staging_id,
            category
        );

        handle
            .tx
            .send(UploadArtifactRequest {
                upload_id: handle.staging_id.clone(),
                env: env.into(),
                destination: destination.into(),
                file_name: file_name.into(),
                file_content: file_content.into(),
                category: category.into(),
            })
            .await?;

        Ok(())
    }

    pub async fn commit_artifact_upload(
        &self,
        handle: UploadFileHandle,
    ) -> anyhow::Result<ArtifactID> {
        let staging_id = handle.staging_id;
        let upload_file_handle = handle.handle;

        drop(handle.tx);

        upload_file_handle.await??;

        tracing::info!("commiting upload: {}", staging_id);

        let mut client = self.artifact_client().await?;
        let res = client
            .commit_artifact(CommitArtifactRequest {
                upload_id: staging_id,
            })
            .await
            .map_err(grpc_err)
            .context("grpc commit artifact")?;

        let msg = res.into_inner();

        Ok(msg.artifact_id.try_into()?)
    }

    async fn channel(&self) -> anyhow::Result<Channel> {
        let channel = self
            .channel
            .get_or_try_init(move || async move {
                let channel = Channel::from_shared(self.host.clone())?
                    .tls_config(ClientTlsConfig::new().with_enabled_roots())?
                    .initial_stream_window_size(Some(DOWNLOAD_STREAM_WINDOW))
                    .initial_connection_window_size(Some(DOWNLOAD_CONNECTION_WINDOW))
                    .connect()
                    .await?;

                Ok::<_, anyhow::Error>(channel)
            })
            .await?;

        Ok(channel.clone())
    }

    fn auth_channel(&self, channel: Channel) -> AuthMiddleware<Channel> {
        ServiceBuilder::new()
            .layer(self.auth_middleware_layer.clone())
            .service(channel)
    }

    async fn release_client(
        &self,
    ) -> anyhow::Result<ReleaseServiceClient<AuthMiddleware<Channel>>> {
        let client = self
            .release_client
            .get_or_try_init(move || async move {
                let channel = self.auth_channel(self.channel().await?);
                Ok::<_, anyhow::Error>(ReleaseServiceClient::new(channel))
            })
            .await?;

        Ok(client.clone())
    }

    pub async fn health_client(
        &self,
    ) -> anyhow::Result<
        forest_grpc_interface::release_health_service_client::ReleaseHealthServiceClient<
            AuthMiddleware<Channel>,
        >,
    > {
        let channel = self.auth_channel(self.channel().await?);
        Ok(
            forest_grpc_interface::release_health_service_client::ReleaseHealthServiceClient::new(
                channel,
            ),
        )
    }

    async fn registry_client(
        &self,
    ) -> anyhow::Result<RegistryServiceClient<AuthMiddleware<Channel>>> {
        let client = self
            .registry_client
            .get_or_try_init(move || async move {
                let channel = self.auth_channel(self.channel().await?);
                Ok::<_, anyhow::Error>(RegistryServiceClient::new(channel))
            })
            .await?;

        Ok(client.clone())
    }

    async fn artifact_client(
        &self,
    ) -> anyhow::Result<ArtifactServiceClient<AuthMiddleware<Channel>>> {
        let client = self
            .artifact_client
            .get_or_try_init(move || async move {
                let channel = self.auth_channel(self.channel().await?);
                Ok::<_, anyhow::Error>(ArtifactServiceClient::new(channel))
            })
            .await?;

        Ok(client.clone())
    }

    async fn policy_script_client(
        &self,
    ) -> anyhow::Result<PolicyScriptServiceClient<AuthMiddleware<Channel>>> {
        let client = self
            .policy_script_client
            .get_or_try_init(move || async move {
                let channel = self.auth_channel(self.channel().await?);
                Ok::<_, anyhow::Error>(PolicyScriptServiceClient::new(channel))
            })
            .await?;

        Ok(client.clone())
    }

    pub async fn publish_policy_script(
        &self,
        organisation: &str,
        name: &str,
        script: &str,
    ) -> anyhow::Result<PublishPolicyScriptResponse> {
        let response = self
            .policy_script_client()
            .await?
            .publish_policy_script(PublishPolicyScriptRequest {
                organisation: organisation.to_string(),
                name: name.to_string(),
                script: script.to_string(),
            })
            .await
            .map_err(grpc_err)
            .context("publish policy script (grpc)")?;

        Ok(response.into_inner())
    }

    pub async fn retire_policy_script(
        &self,
        organisation: &str,
        name: &str,
    ) -> anyhow::Result<PolicyScript> {
        let response = self
            .policy_script_client()
            .await?
            .retire_policy_script(RetirePolicyScriptRequest {
                organisation: organisation.to_string(),
                name: name.to_string(),
            })
            .await
            .map_err(grpc_err)
            .context("retire policy script (grpc)")?;

        response
            .into_inner()
            .policy_script
            .context("the server returned no policy script")
    }

    pub async fn list_policy_scripts(
        &self,
        organisation: &str,
    ) -> anyhow::Result<Vec<PolicyScript>> {
        let response = self
            .policy_script_client()
            .await?
            .list_policy_scripts(ListPolicyScriptsRequest {
                organisation: organisation.to_string(),
            })
            .await
            .map_err(grpc_err)
            .context("list policy scripts (grpc)")?;

        Ok(response.into_inner().policy_scripts)
    }

    pub async fn get_policy_script(
        &self,
        organisation: &str,
        name: &str,
        version: Option<u32>,
    ) -> anyhow::Result<GetPolicyScriptResponse> {
        let response = self
            .policy_script_client()
            .await?
            .get_policy_script(GetPolicyScriptRequest {
                organisation: organisation.to_string(),
                name: name.to_string(),
                version,
            })
            .await
            .map_err(grpc_err)
            .context("get policy script (grpc)")?;

        Ok(response.into_inner())
    }

    async fn secret_client(&self) -> anyhow::Result<SecretServiceClient<AuthMiddleware<Channel>>> {
        let client = self
            .secret_client
            .get_or_try_init(move || async move {
                let channel = self.auth_channel(self.channel().await?);
                Ok::<_, anyhow::Error>(SecretServiceClient::new(channel))
            })
            .await?;

        Ok(client.clone())
    }

    pub async fn set_secret(
        &self,
        organisation: &str,
        name: &str,
        value: &str,
        settings: SecretSettingsRequest,
    ) -> anyhow::Result<OrgSecret> {
        let response = self
            .secret_client()
            .await?
            .set_secret(SetSecretRequest {
                organisation: organisation.to_string(),
                name: name.to_string(),
                value: value.to_string(),
                description: settings.description,
                rotate_after_days: settings.rotate_after_days,
                use_policy: settings
                    .use_policy
                    .map(|selectors| SecretUsePolicy { selectors }),
            })
            .await
            .map_err(grpc_err)
            .context("set secret (grpc)")?;

        response
            .into_inner()
            .secret
            .context("the server returned no secret")
    }

    pub async fn list_secrets(&self, organisation: &str) -> anyhow::Result<Vec<OrgSecret>> {
        let response = self
            .secret_client()
            .await?
            .list_secrets(ListSecretsRequest {
                organisation: organisation.to_string(),
            })
            .await
            .map_err(grpc_err)
            .context("list secrets (grpc)")?;

        Ok(response.into_inner().secrets)
    }

    pub async fn get_secret(&self, organisation: &str, name: &str) -> anyhow::Result<OrgSecret> {
        let response = self
            .secret_client()
            .await?
            .get_secret(GetSecretRequest {
                organisation: organisation.to_string(),
                name: name.to_string(),
            })
            .await
            .map_err(grpc_err)
            .context("get secret (grpc)")?;

        response
            .into_inner()
            .secret
            .context("the server returned no secret")
    }

    pub async fn update_secret(
        &self,
        organisation: &str,
        name: &str,
        settings: SecretSettingsRequest,
    ) -> anyhow::Result<OrgSecret> {
        let response = self
            .secret_client()
            .await?
            .update_secret(UpdateSecretRequest {
                organisation: organisation.to_string(),
                name: name.to_string(),
                description: settings.description,
                rotate_after_days: settings.rotate_after_days,
                use_policy: settings
                    .use_policy
                    .map(|selectors| SecretUsePolicy { selectors }),
                expected_use_policy: None,
            })
            .await
            .map_err(grpc_err)
            .context("update secret (grpc)")?;

        response
            .into_inner()
            .secret
            .context("the server returned no secret")
    }

    pub async fn list_secret_versions(
        &self,
        organisation: &str,
        name: &str,
    ) -> anyhow::Result<Vec<SecretVersion>> {
        let response = self
            .secret_client()
            .await?
            .list_secret_versions(ListSecretVersionsRequest {
                organisation: organisation.to_string(),
                name: name.to_string(),
            })
            .await
            .map_err(grpc_err)
            .context("list secret versions (grpc)")?;

        Ok(response.into_inner().versions)
    }

    pub async fn disable_secret_version(
        &self,
        organisation: &str,
        name: &str,
        version: i64,
    ) -> anyhow::Result<()> {
        self.secret_client()
            .await?
            .disable_secret_version(DisableSecretVersionRequest {
                organisation: organisation.to_string(),
                name: name.to_string(),
                version,
            })
            .await
            .map_err(grpc_err)
            .context("disable secret version (grpc)")?;

        Ok(())
    }

    pub async fn delete_secret(&self, organisation: &str, name: &str) -> anyhow::Result<()> {
        self.secret_client()
            .await?
            .delete_secret(DeleteSecretRequest {
                organisation: organisation.to_string(),
                name: name.to_string(),
            })
            .await
            .map_err(grpc_err)
            .context("delete secret (grpc)")?;

        Ok(())
    }

    pub async fn move_destination_metadata_to_secret(
        &self,
        organisation: &str,
        destination: &str,
        key: &str,
        secret: &str,
        overwrite: bool,
    ) -> anyhow::Result<MoveDestinationMetadataToSecretResponse> {
        let response = self
            .destination_client()
            .await?
            .move_destination_metadata_to_secret(MoveDestinationMetadataToSecretRequest {
                organisation: organisation.to_string(),
                name: destination.to_string(),
                key: key.to_string(),
                secret: secret.to_string(),
                overwrite,
            })
            .await
            .map_err(grpc_err)
            .context("move destination metadata to secret (grpc)")?;

        Ok(response.into_inner())
    }

    async fn destination_client(
        &self,
    ) -> anyhow::Result<DestinationServiceClient<AuthMiddleware<Channel>>> {
        let client = self
            .destination_client
            .get_or_try_init(move || async move {
                let channel = self.auth_channel(self.channel().await?);
                Ok::<_, anyhow::Error>(DestinationServiceClient::new(channel))
            })
            .await?;

        Ok(client.clone())
    }

    async fn terraform_state_client(
        &self,
    ) -> anyhow::Result<TerraformStateServiceClient<AuthMiddleware<Channel>>> {
        let client = self
            .terraform_state_client
            .get_or_try_init(move || async move {
                let channel = self.auth_channel(self.channel().await?);
                Ok::<_, anyhow::Error>(TerraformStateServiceClient::new(channel))
            })
            .await?;

        Ok(client.clone())
    }

    pub async fn issue_terraform_state_credential(
        &self,
        state: TerraformStateRef,
        write: bool,
        plan: bool,
        ttl_seconds: u64,
    ) -> anyhow::Result<IssueTerraformStateCredentialResponse> {
        let org = state.organisation.clone();
        Ok(self
            .terraform_state_client()
            .await?
            .issue_terraform_state_credential(IssueTerraformStateCredentialRequest {
                state: Some(state),
                write,
                plan,
                ttl_seconds,
            })
            .await
            .map_err(|s| state_err(s, &org))
            .context("issue terraform state credential (grpc)")?
            .into_inner())
    }

    pub async fn get_terraform_state(
        &self,
        state: TerraformStateRef,
        version: i64,
    ) -> anyhow::Result<GetTerraformStateResponse> {
        let org = state.organisation.clone();
        Ok(self
            .terraform_state_client()
            .await?
            .max_decoding_message_size(forest_models::MAX_TERRAFORM_STATE_RESPONSE_BYTES)
            .get_terraform_state(GetTerraformStateRequest {
                state: Some(state),
                version,
            })
            .await
            .map_err(|s| state_err(s, &org))
            .context("get terraform state (grpc)")?
            .into_inner())
    }

    pub async fn list_terraform_state_versions(
        &self,
        state: TerraformStateRef,
        limit: u32,
    ) -> anyhow::Result<ListTerraformStateVersionsResponse> {
        let org = state.organisation.clone();
        Ok(self
            .terraform_state_client()
            .await?
            .list_terraform_state_versions(ListTerraformStateVersionsRequest {
                state: Some(state),
                limit,
            })
            .await
            .map_err(|s| state_err(s, &org))
            .context("list terraform state versions (grpc)")?
            .into_inner())
    }

    pub async fn force_unlock_terraform_state(
        &self,
        state: TerraformStateRef,
    ) -> anyhow::Result<ForceUnlockTerraformStateResponse> {
        let org = state.organisation.clone();
        Ok(self
            .terraform_state_client()
            .await?
            .force_unlock_terraform_state(ForceUnlockTerraformStateRequest { state: Some(state) })
            .await
            .map_err(|s| state_err(s, &org))
            .context("force-unlock terraform state (grpc)")?
            .into_inner())
    }

    async fn environment_client(
        &self,
    ) -> anyhow::Result<EnvironmentServiceClient<AuthMiddleware<Channel>>> {
        let client = self
            .environment_client
            .get_or_try_init(move || async move {
                let channel = self.auth_channel(self.channel().await?);
                Ok::<_, anyhow::Error>(EnvironmentServiceClient::new(channel))
            })
            .await?;

        Ok(client.clone())
    }

    async fn organisation_client(
        &self,
    ) -> anyhow::Result<OrganisationServiceClient<AuthMiddleware<Channel>>> {
        let client = self
            .organisation_client
            .get_or_try_init(move || async move {
                let channel = self.auth_channel(self.channel().await?);
                Ok::<_, anyhow::Error>(OrganisationServiceClient::new(channel))
            })
            .await?;

        Ok(client.clone())
    }

    async fn oauth_apps_client(
        &self,
    ) -> anyhow::Result<OAuthAppsServiceClient<AuthMiddleware<Channel>>> {
        let client = self
            .oauth_apps_client
            .get_or_try_init(move || async move {
                let channel = self.auth_channel(self.channel().await?);
                Ok::<_, anyhow::Error>(OAuthAppsServiceClient::new(channel))
            })
            .await?;

        Ok(client.clone())
    }

    pub async fn create_oauth_app(
        &self,
        organisation_id: &str,
        name: &str,
        description: &str,
        homepage_url: &str,
        redirect_uris: Vec<String>,
        scopes: Vec<String>,
        grant_types: Vec<String>,
        public: bool,
    ) -> anyhow::Result<CreateOAuthAppResponse> {
        let mut client = self.oauth_apps_client().await?;
        let resp = client
            .create_o_auth_app(CreateOAuthAppRequest {
                organisation_id: organisation_id.into(),
                name: name.into(),
                description: description.into(),
                homepage_url: homepage_url.into(),
                redirect_uris,
                scopes,
                grant_types,
                public,
            })
            .await
            .map_err(grpc_err)
            .context("create oauth app")?;
        Ok(resp.into_inner())
    }

    pub async fn list_oauth_apps(&self, organisation_id: &str) -> anyhow::Result<Vec<OAuthApp>> {
        let mut client = self.oauth_apps_client().await?;
        let resp = client
            .list_o_auth_apps(ListOAuthAppsRequest {
                organisation_id: organisation_id.into(),
            })
            .await
            .map_err(grpc_err)
            .context("list oauth apps")?;
        Ok(resp.into_inner().apps)
    }

    pub async fn get_oauth_app(
        &self,
        organisation_id: &str,
        app_id: &str,
    ) -> anyhow::Result<Option<OAuthApp>> {
        let mut client = self.oauth_apps_client().await?;
        let resp = client
            .get_o_auth_app(GetOAuthAppRequest {
                organisation_id: organisation_id.into(),
                app_id: app_id.into(),
            })
            .await
            .map_err(grpc_err)
            .context("get oauth app")?;
        Ok(resp.into_inner().app)
    }

    pub async fn update_oauth_app(
        &self,
        request: UpdateOAuthAppRequest,
    ) -> anyhow::Result<Option<OAuthApp>> {
        let mut client = self.oauth_apps_client().await?;
        let resp = client
            .update_o_auth_app(request)
            .await
            .map_err(grpc_err)
            .context("update oauth app")?;
        Ok(resp.into_inner().app)
    }

    pub async fn rotate_oauth_app_secret(
        &self,
        organisation_id: &str,
        app_id: &str,
    ) -> anyhow::Result<RotateOAuthAppSecretResponse> {
        let mut client = self.oauth_apps_client().await?;
        let resp = client
            .rotate_o_auth_app_secret(RotateOAuthAppSecretRequest {
                organisation_id: organisation_id.into(),
                app_id: app_id.into(),
            })
            .await
            .map_err(grpc_err)
            .context("rotate oauth app secret")?;
        Ok(resp.into_inner())
    }

    pub async fn delete_oauth_app(
        &self,
        organisation_id: &str,
        app_id: &str,
    ) -> anyhow::Result<()> {
        let mut client = self.oauth_apps_client().await?;
        client
            .delete_o_auth_app(DeleteOAuthAppRequest {
                organisation_id: organisation_id.into(),
                app_id: app_id.into(),
            })
            .await
            .map_err(grpc_err)
            .context("delete oauth app")?;
        Ok(())
    }

    pub async fn create_organisation(
        &self,
        name: &str,
    ) -> anyhow::Result<CreateOrganisationResponse> {
        let mut client = self.organisation_client().await?;
        let resp = client
            .create_organisation(CreateOrganisationRequest { name: name.into() })
            .await
            .map_err(grpc_err)
            .context("create organisation")?;
        Ok(resp.into_inner())
    }

    pub async fn get_organisation(
        &self,
        identifier: get_organisation_request::Identifier,
    ) -> anyhow::Result<Option<Organisation>> {
        let mut client = self.organisation_client().await?;
        let resp = client
            .get_organisation(GetOrganisationRequest {
                identifier: Some(identifier),
            })
            .await
            .map_err(grpc_err)
            .context("get organisation")?;
        Ok(resp.into_inner().organisation)
    }

    pub async fn search_organisations(
        &self,
        query: &str,
        page_size: i32,
        page_token: &str,
    ) -> anyhow::Result<SearchOrganisationsResponse> {
        let mut client = self.organisation_client().await?;
        let resp = client
            .search_organisations(SearchOrganisationsRequest {
                query: query.into(),
                page_size,
                page_token: page_token.into(),
            })
            .await
            .map_err(grpc_err)
            .context("search organisations")?;
        Ok(resp.into_inner())
    }

    pub async fn list_my_organisations(
        &self,
        role: &str,
    ) -> anyhow::Result<ListMyOrganisationsResponse> {
        let mut client = self.organisation_client().await?;
        let resp = client
            .list_my_organisations(ListMyOrganisationsRequest { role: role.into() })
            .await
            .map_err(grpc_err)
            .context("list my organisations")?;
        Ok(resp.into_inner())
    }

    pub async fn add_organisation_member(
        &self,
        organisation_id: &str,
        user_id: &str,
        role: &str,
    ) -> anyhow::Result<AddMemberResponse> {
        let mut client = self.organisation_client().await?;
        let resp = client
            .add_member(AddMemberRequest {
                organisation_id: organisation_id.into(),
                user_id: user_id.into(),
                role: role.into(),
            })
            .await
            .map_err(grpc_err)
            .context("add organisation member")?;
        Ok(resp.into_inner())
    }

    pub async fn remove_organisation_member(
        &self,
        organisation_id: &str,
        user_id: &str,
    ) -> anyhow::Result<RemoveMemberResponse> {
        let mut client = self.organisation_client().await?;
        let resp = client
            .remove_member(RemoveMemberRequest {
                organisation_id: organisation_id.into(),
                user_id: user_id.into(),
            })
            .await
            .map_err(grpc_err)
            .context("remove organisation member")?;
        Ok(resp.into_inner())
    }

    pub async fn update_organisation_member_role(
        &self,
        organisation_id: &str,
        user_id: &str,
        role: &str,
    ) -> anyhow::Result<UpdateMemberRoleResponse> {
        let mut client = self.organisation_client().await?;
        let resp = client
            .update_member_role(UpdateMemberRoleRequest {
                organisation_id: organisation_id.into(),
                user_id: user_id.into(),
                role: role.into(),
            })
            .await
            .map_err(grpc_err)
            .context("update organisation member role")?;
        Ok(resp.into_inner())
    }

    pub async fn list_organisation_members(
        &self,
        organisation_id: &str,
        page_size: i32,
        page_token: &str,
    ) -> anyhow::Result<ListMembersResponse> {
        let mut client = self.organisation_client().await?;
        let resp = client
            .list_members(ListMembersRequest {
                organisation_id: organisation_id.into(),
                page_size,
                page_token: page_token.into(),
            })
            .await
            .map_err(grpc_err)
            .context("list organisation members")?;
        Ok(resp.into_inner())
    }

    async fn notification_client(
        &self,
    ) -> anyhow::Result<NotificationServiceClient<AuthMiddleware<Channel>>> {
        let client = self
            .notification_client
            .get_or_try_init(move || async move {
                let channel = self.auth_channel(self.channel().await?);
                Ok::<_, anyhow::Error>(NotificationServiceClient::new(channel))
            })
            .await?;

        Ok(client.clone())
    }

    async fn users_client(&self) -> anyhow::Result<UsersServiceClient<Channel>> {
        let client = self
            .users_client
            .get_or_try_init(move || async move {
                let channel = self.channel().await?;
                Ok::<_, anyhow::Error>(UsersServiceClient::new(channel))
            })
            .await?;

        Ok(client.clone())
    }

    async fn auth_users_client(
        &self,
    ) -> anyhow::Result<UsersServiceClient<AuthMiddleware<Channel>>> {
        let client = self
            .auth_users_client
            .get_or_try_init(move || async move {
                let channel = self.auth_channel(self.channel().await?);
                Ok::<_, anyhow::Error>(UsersServiceClient::new(channel))
            })
            .await?;

        Ok(client.clone())
    }

    pub async fn register(
        &self,
        username: &str,
        email: &str,
        password: &str,
    ) -> anyhow::Result<RegisterResponse> {
        let mut client = self.users_client().await?;
        let resp = client
            .register(RegisterRequest {
                username: username.into(),
                email: email.into(),
                password: password.into(),
            })
            .await
            .map_err(grpc_err)
            .context("register")?;
        Ok(resp.into_inner())
    }

    pub async fn login(
        &self,
        identifier: login_request::Identifier,
        password: &str,
    ) -> anyhow::Result<LoginResponse> {
        let mut client = self.users_client().await?;
        let resp = client
            .login(LoginRequest {
                identifier: Some(identifier),
                password: password.into(),
            })
            .await
            .map_err(grpc_err)
            .context("login")?;
        Ok(resp.into_inner())
    }

    pub async fn initiate_device_login(
        &self,
        client_name: &str,
        client_version: &str,
    ) -> anyhow::Result<InitiateDeviceLoginResponse> {
        let mut client = self.users_client().await?;
        let resp = client
            .initiate_device_login(InitiateDeviceLoginRequest {
                client_name: client_name.into(),
                client_version: client_version.into(),
                scopes: vec![],
            })
            .await
            .map_err(grpc_err)
            .context("initiate device login")?;
        Ok(resp.into_inner())
    }

    pub async fn poll_device_login(
        &self,
        device_code: &str,
    ) -> anyhow::Result<PollDeviceLoginResponse> {
        let mut client = self.users_client().await?;
        let resp = client
            .poll_device_login(PollDeviceLoginRequest {
                device_code: device_code.into(),
            })
            .await
            .map_err(grpc_err)
            .context("poll device login")?;
        Ok(resp.into_inner())
    }

    pub async fn verify_login_mfa(
        &self,
        mfa_session_token: &str,
        code: &str,
    ) -> anyhow::Result<VerifyLoginMfaResponse> {
        let mut client = self.users_client().await?;
        let resp = client
            .verify_login_mfa(VerifyLoginMfaRequest {
                mfa_session_token: mfa_session_token.into(),
                code: code.into(),
            })
            .await
            .map_err(grpc_err)
            .context("verify login mfa")?;
        Ok(resp.into_inner())
    }

    pub async fn refresh_token(&self, refresh_token: &str) -> anyhow::Result<RefreshTokenResponse> {
        let mut client = self.users_client().await?;
        let resp = client
            .refresh_token(RefreshTokenRequest {
                refresh_token: refresh_token.into(),
            })
            .await
            .map_err(grpc_err)
            .context("refresh token")?;
        Ok(resp.into_inner())
    }

    pub async fn logout(&self, refresh_token: &str) -> anyhow::Result<()> {
        let mut client = self.auth_users_client().await?;
        client
            .logout(LogoutRequest {
                refresh_token: refresh_token.into(),
            })
            .await
            .map_err(grpc_err)
            .context("logout")?;
        Ok(())
    }

    pub async fn get_user(
        &self,
        identifier: get_user_request::Identifier,
    ) -> anyhow::Result<Option<User>> {
        let mut client = self.auth_users_client().await?;
        let resp = client
            .get_user(GetUserRequest {
                identifier: Some(identifier),
            })
            .await
            .map_err(grpc_err)
            .context("get user")?;
        Ok(resp.into_inner().user)
    }

    pub async fn issue_assertion(
        &self,
        audience: &str,
        ttl_seconds: u32,
    ) -> anyhow::Result<IssueAssertionResponse> {
        let mut client = self.auth_users_client().await?;
        let resp = client
            .issue_assertion(IssueAssertionRequest {
                audience: audience.into(),
                ttl_seconds,
            })
            .await
            .map_err(grpc_err)
            .context("issue assertion")?;
        Ok(resp.into_inner())
    }

    pub async fn update_user(
        &self,
        user_id: &str,
        username: Option<String>,
    ) -> anyhow::Result<Option<User>> {
        let mut client = self.auth_users_client().await?;
        let resp = client
            .update_user(UpdateUserRequest {
                user_id: user_id.into(),
                username,
                profile_picture_url: None,
            })
            .await
            .map_err(grpc_err)
            .context("update user")?;
        Ok(resp.into_inner().user)
    }

    pub async fn delete_user(&self, user_id: &str) -> anyhow::Result<()> {
        let mut client = self.auth_users_client().await?;
        client
            .delete_user(DeleteUserRequest {
                user_id: user_id.into(),
            })
            .await
            .map_err(grpc_err)
            .context("delete user")?;
        Ok(())
    }

    pub async fn list_users(
        &self,
        page_size: i32,
        page_token: &str,
        search: Option<String>,
    ) -> anyhow::Result<ListUsersResponse> {
        let mut client = self.auth_users_client().await?;
        let resp = client
            .list_users(ListUsersRequest {
                page_size,
                page_token: page_token.into(),
                search,
            })
            .await
            .map_err(grpc_err)
            .context("list users")?;
        Ok(resp.into_inner())
    }

    pub async fn change_password(
        &self,
        user_id: &str,
        current_password: &str,
        new_password: &str,
    ) -> anyhow::Result<()> {
        let mut client = self.auth_users_client().await?;
        client
            .change_password(ChangePasswordRequest {
                user_id: user_id.into(),
                current_password: current_password.into(),
                new_password: new_password.into(),
            })
            .await
            .map_err(grpc_err)
            .context("change password")?;
        Ok(())
    }

    pub async fn create_personal_access_token(
        &self,
        user_id: &str,
        name: &str,
        scopes: Vec<String>,
        expires_in_seconds: i64,
    ) -> anyhow::Result<CreatePersonalAccessTokenResponse> {
        let mut client = self.auth_users_client().await?;
        let resp = client
            .create_personal_access_token(CreatePersonalAccessTokenRequest {
                user_id: user_id.into(),
                name: name.into(),
                scopes,
                expires_in_seconds,
            })
            .await
            .map_err(grpc_err)
            .context("create personal access token")?;
        Ok(resp.into_inner())
    }

    pub async fn list_personal_access_tokens(
        &self,
        user_id: &str,
    ) -> anyhow::Result<Vec<PersonalAccessToken>> {
        let mut client = self.auth_users_client().await?;
        let resp = client
            .list_personal_access_tokens(ListPersonalAccessTokensRequest {
                user_id: user_id.into(),
            })
            .await
            .map_err(grpc_err)
            .context("list personal access tokens")?;
        Ok(resp.into_inner().tokens)
    }

    pub async fn delete_personal_access_token(&self, token_id: &str) -> anyhow::Result<()> {
        let mut client = self.auth_users_client().await?;
        client
            .delete_personal_access_token(DeletePersonalAccessTokenRequest {
                token_id: token_id.into(),
            })
            .await
            .map_err(grpc_err)
            .context("delete personal access token")?;
        Ok(())
    }

    pub async fn list_files(
        &self,
        component_id: &str,
        f: impl Fn(ComponentFile),
    ) -> anyhow::Result<()> {
        let mut client = self.registry_client().await?;
        let resp = client
            .get_component_files(GetComponentFilesRequest {
                component_id: component_id.into(),
            })
            .await
            .map_err(grpc_err)?;

        let mut stream = resp.into_inner();
        while let Some(msg) = stream.message().await.map_err(grpc_err)? {
            let Some(msg) = msg.msg else { return Ok(()) };

            match msg {
                Msg::Done(_) => {
                    tracing::info!("done receiving items");
                    break;
                }
                Msg::ComponentFile(component_file) => {
                    f(component_file);
                }
            }
        }

        Ok(())
    }

    pub async fn get_component_files(
        &self,
        component_id: &str,
    ) -> anyhow::Result<impl Stream<Item = anyhow::Result<ComponentFile>>> {
        let mut client = self.registry_client().await?;
        let resp = client
            .get_component_files(GetComponentFilesRequest {
                component_id: component_id.into(),
            })
            .await
            .map_err(grpc_err)?;

        let (mut tx, rx) = futures::channel::mpsc::channel(10);

        tokio::spawn(async move {
            let mut stream = resp.into_inner();
            loop {
                let Ok(message) = stream.message().await else {
                    tx.send(Err(anyhow::anyhow!("failed to read next item")))
                        .await
                        .expect("failed to send end result");
                    tx.close_channel();

                    return;
                };
                if let Some(msg) = message {
                    let Some(msg) = msg.msg else {
                        return;
                    };

                    match msg {
                        Msg::Done(_) => {
                            tracing::info!("done receiving items");
                            tx.close_channel();

                            break;
                        }
                        Msg::ComponentFile(component_file) => {
                            tx.send(Ok(component_file))
                                .await
                                .expect("to be able to send item");
                        }
                    }
                } else {
                    break;
                }
            }

            tx.close_channel();
        });

        Ok(rx.into_stream())
    }

    pub async fn annotate_artifact(
        &self,
        artifact_id: &ArtifactID,
        metadata: &HashMap<String, String>,
        source: &Source,
        context: &ArtifactContext,
        project: &models::project::Project,
        reference: &models::reference::Reference,
        annotation_only: bool,
    ) -> anyhow::Result<String> {
        let mut client = self.release_client().await?;

        let resp = client
            .annotate_release(AnnotateReleaseRequest {
                artifact_id: artifact_id.to_string(),
                metadata: metadata.clone(),
                source: Some(source.clone().into()),
                context: Some(context.clone().into()),
                project: Some(project.clone().into()),
                r#ref: Some(reference.clone().into()),
                annotation_only,
            })
            .await
            .map_err(grpc_err)
            .context("annotate artifact")?;

        let resp = resp.into_inner();

        Ok(resp.artifact.context("no artifact found")?.slug)
    }

    pub async fn get_release_annotation_by_slug(
        &self,
        slug: &str,
    ) -> anyhow::Result<ReleaseAnnotation> {
        let mut client = self.release_client().await?;

        let resp = client
            .get_artifact_by_slug(GetArtifactBySlugRequest { slug: slug.into() })
            .await
            .map_err(grpc_err)
            .context("get release annotation by slug")?;

        let res = resp.into_inner();

        res.artifact
            .ok_or(anyhow::anyhow!("artifact could not be found"))?
            .try_into()
            .context("release annotation")
    }

    pub async fn report_release_failed(
        &self,
        slug: &str,
        reason: &str,
        destination: Option<String>,
        environment: Option<String>,
    ) -> anyhow::Result<()> {
        let mut client = self.release_client().await?;

        client
            .report_release_failed(ReportReleaseFailedRequest {
                slug: slug.into(),
                reason: reason.into(),
                destination,
                environment,
            })
            .await
            .map_err(grpc_err)
            .context("report release failed")?;

        Ok(())
    }

    pub async fn get_release_annotation_with_project_by_slug(
        &self,
        slug: &str,
    ) -> anyhow::Result<(ReleaseAnnotation, crate::models::project::Project)> {
        let mut client = self.release_client().await?;

        let resp = client
            .get_artifact_by_slug(GetArtifactBySlugRequest { slug: slug.into() })
            .await
            .map_err(grpc_err)
            .context("get artifact by slug")?;

        let artifact = resp
            .into_inner()
            .artifact
            .ok_or_else(|| anyhow::anyhow!("artifact could not be found"))?;

        let project = artifact
            .project
            .clone()
            .ok_or_else(|| anyhow::anyhow!("artifact missing project"))?;

        let annotation: ReleaseAnnotation = artifact.try_into().context("release annotation")?;

        Ok((annotation, project.into()))
    }

    pub async fn get_release_annotations_by_project(
        &self,
        organisation: &str,
        project: &str,
    ) -> anyhow::Result<Vec<ReleaseAnnotation>> {
        let mut client = self.release_client().await?;

        let resp = client
            .get_artifacts_by_project(GetArtifactsByProjectRequest {
                project: Some(Project {
                    organisation: organisation.into(),
                    project: project.into(),
                    readme: String::new(),
                    description: String::new(),
                    metadata: Some(Default::default()),
                }),
            })
            .await
            .map_err(grpc_err)
            .context("get releases by project")?;

        let res = resp.into_inner();

        res.artifact
            .into_iter()
            .map(|a| a.try_into())
            .collect::<anyhow::Result<Vec<_>>>()
    }

    pub async fn release(
        &self,
        artifact_id: Uuid,
        destination: &[String],
        environments: &[String],
        force: bool,
        use_pipeline: bool,
    ) -> anyhow::Result<ReleaseResult> {
        let mut client = self.release_client().await?;

        let response = client
            .release(ReleaseRequest {
                artifact_id: artifact_id.to_string(),
                destinations: destination.into(),
                environments: environments.into(),
                force,
                use_pipeline,
                prepare_only: false,
            })
            .await
            .map_err(grpc_err)
            .context("release (grpc)")?;

        let resp = response.into_inner();

        let release_intent_id = resp
            .intents
            .first()
            .map(|i| i.release_intent_id.clone())
            .context("no intents returned")?;

        Ok(ReleaseResult {
            release_intent_id: release_intent_id.parse().context("release_intent_id")?,
            projection_receipt: resp.projection_receipt,
            releases: resp
                .intents
                .into_iter()
                .map(|i| ReleaseIntentInfo {
                    destination: i.destination,
                    environment: i.environment,
                })
                .collect(),
        })
    }

    pub async fn validate_release(
        &self,
        artifact_id: Uuid,
        destination: &[String],
        environments: &[String],
    ) -> anyhow::Result<ValidateReleaseResult> {
        let mut client = self.release_client().await?;

        let response = client
            .validate_release(ValidateReleaseRequest {
                artifact_id: artifact_id.to_string(),
                destinations: destination.into(),
                environments: environments.into(),
            })
            .await
            .map_err(grpc_err)
            .context("validate release (grpc)")?;

        let response = response.into_inner();
        Ok(ValidateReleaseResult {
            release_intent_id: response
                .release_intent_id
                .parse()
                .context("validation release_intent_id")?,
            release_id: response.release_id,
            valid: response.valid,
            error_count: response.error_count,
            warning_count: response.warning_count,
            error_message: response.error_message,
        })
    }

    pub async fn wait_release(&self, release_intent_id: Uuid) -> anyhow::Result<WatchOutcome> {
        let outcome = self
            .watch_release(
                release_intent_id,
                release_watch::WatchMode::UntilParked,
                release_watch::ReleaseProgress::default(),
                |event, _| match &event.event {
                    Some(forest_grpc_interface::wait_release_event::Event::StatusUpdate(
                        status,
                    )) => {
                        tracing::debug!(
                            destination =% status.destination,
                            status =% status.status,
                            "received status update"
                        );
                    }
                    Some(forest_grpc_interface::wait_release_event::Event::LogLine(log)) => {
                        match forest_grpc_interface::LogChannel::try_from(log.channel) {
                            Ok(forest_grpc_interface::LogChannel::Stderr) => {
                                eprintln!("{}: {}", log.destination, log.line);
                            }
                            _ => {
                                println!("{}: {}", log.destination, log.line);
                            }
                        }
                    }
                    Some(forest_grpc_interface::wait_release_event::Event::StageUpdate(stage)) => {
                        tracing::debug!(
                            stage_id =% stage.stage_id,
                            stage_type =% stage.stage_type,
                            status =% stage.status,
                            "received stage update"
                        );

                        let awaiting =
                            stage.approval_status.as_deref() == Some("AWAITING_APPROVAL");
                        let icon = match stage.status.as_str() {
                            _ if awaiting => "⏸",
                            "SUCCEEDED" => "✓",
                            "ACTIVE" => "▶",
                            "FAILED" | "CANCELLED" => "✗",
                            "SUPERSEDED" => "⇥",
                            "PENDING" => "◌",
                            _ => "•",
                        };

                        eprintln!(
                            "  {icon} stage {}: {}({}) [{}{}]",
                            stage.stage_id,
                            stage.stage_type,
                            stage.started_at.as_deref().unwrap_or(""),
                            stage.status,
                            if awaiting { ", AWAITING_APPROVAL" } else { "" },
                        );

                        if let Some(wait_until) = &stage.wait_until {
                            eprintln!("    wait until: {wait_until}");
                        }
                        if let Some(err) = &stage.error_message {
                            eprintln!("    error: {err}");
                        }
                    }
                    Some(forest_grpc_interface::wait_release_event::Event::ReplayComplete(_))
                    | None => {}
                },
            )
            .await?;

        if outcome.end == release_watch::WatchEnd::Terminal
            && outcome.result.destinations.is_empty()
        {
            anyhow::bail!("stream ended without any status updates");
        }

        Ok(outcome)
    }

    pub async fn get_organisations(&self) -> anyhow::Result<Vec<OrganisationName>> {
        let mut client = self.release_client().await?;

        let response = client
            .get_organisations(GetOrganisationsRequest {})
            .await
            .map_err(grpc_err)
            .context("get organisations (grpc)")?;
        let resp = response.into_inner();

        Ok(resp.organisations.into_iter().map(|r| r.into()).collect())
    }

    pub async fn get_projects(&self, query: GetProjectsQuery) -> anyhow::Result<Vec<ProjectName>> {
        let query = match query {
            GetProjectsQuery::Organisation(org) => Query::Organisation(org.into()),
        };
        let mut client = self.release_client().await?;

        let response = client
            .get_projects(GetProjectsRequest { query: Some(query) })
            .await
            .map_err(grpc_err)
            .context("get projects (grpc)")?;
        let resp = response.into_inner();

        Ok(resp.projects.into_iter().map(|r| r.into()).collect())
    }

    pub async fn project_id(&self, organisation: &str, project: &str) -> anyhow::Result<Uuid> {
        let response = self
            .release_client()
            .await?
            .get_project(GetProjectRequest {
                organisation: organisation.into(),
                project: project.into(),
            })
            .await
            .map_err(grpc_err)
            .context("get project ID")?
            .into_inner();

        anyhow::ensure!(
            !response.project_id.is_empty(),
            "this Forest server does not report project IDs; upgrade the server"
        );
        Uuid::parse_str(&response.project_id).context("invalid project ID from Forest")
    }

    pub async fn create_project(&self, organisation: &str, project: &str) -> anyhow::Result<()> {
        let mut client = self.release_client().await?;

        client
            .create_project(CreateProjectRequest {
                organisation: organisation.to_string(),
                project: project.to_string(),
            })
            .await
            .map_err(grpc_err)
            .context("create project (grpc)")?;

        Ok(())
    }

    pub async fn update_project(
        &self,
        organisation: &str,
        project: &str,
        readme: Option<String>,
        description: Option<String>,
        metadata: Option<ProjectMetadata>,
    ) -> anyhow::Result<()> {
        let mut client = self.release_client().await?;

        client
            .update_project(UpdateProjectRequest {
                organisation: organisation.to_string(),
                project: project.to_string(),
                readme,
                description,
                metadata,
                visibility: None,
            })
            .await
            .map_err(grpc_err)
            .context("update project (grpc)")?;

        Ok(())
    }

    pub async fn set_organisation_visibility(
        &self,
        organisation: &str,
        visibility: &str,
    ) -> anyhow::Result<()> {
        let mut client = self.organisation_client().await?;

        client
            .set_organisation_visibility(SetOrganisationVisibilityRequest {
                organisation: organisation.to_string(),
                visibility: visibility.to_string(),
            })
            .await
            .map_err(grpc_err)
            .context("set organisation visibility (grpc)")?;

        Ok(())
    }

    pub async fn set_project_visibility(
        &self,
        organisation: &str,
        project: &str,
        visibility: &str,
    ) -> anyhow::Result<()> {
        let mut client = self.release_client().await?;

        client
            .update_project(UpdateProjectRequest {
                organisation: organisation.to_string(),
                project: project.to_string(),
                readme: None,
                description: None,
                metadata: None,
                visibility: Some(visibility.to_string()),
            })
            .await
            .map_err(grpc_err)
            .context("set project visibility (grpc)")?;

        Ok(())
    }

    pub async fn list_destination_types(&self) -> anyhow::Result<Vec<DestinationType>> {
        let mut client = self.destination_client().await?;

        let response = client
            .list_destination_types(ListDestinationTypesRequest {})
            .await
            .map_err(grpc_err)
            .context("list destination types (grpc)")?;
        let resp = response.into_inner();

        Ok(resp
            .types
            .into_iter()
            .map(|t| DestinationType {
                organisation: t.organisation,
                name: t.name,
                version: t.version as usize,
                description: t.description,
                fields: t.fields.into_iter().map(Into::into).collect(),
            })
            .collect())
    }

    pub async fn get_destinations(&self, organisation: &str) -> anyhow::Result<Vec<Destination>> {
        let mut client = self.destination_client().await?;

        let response = client
            .get_destinations(GetDestinationsRequest {
                organisation: organisation.to_string(),
            })
            .await
            .map_err(grpc_err)
            .context("get destinations (grpc)")?;
        let resp = response.into_inner();

        Ok(resp
            .destinations
            .into_iter()
            .map(|r| {
                let sensitive_keys = r.sensitive_keys;
                Destination::new(
                    &r.organisation,
                    &r.name,
                    &r.environment,
                    r.metadata,
                    r.r#type.expect("to always be available").into(),
                )
                .with_sensitive_keys(sensitive_keys)
            })
            .collect())
    }

    pub async fn create_destination(
        &self,
        organisation: &str,
        name: &str,
        environment: &str,
        metadata: HashMap<String, String>,
        sensitive_keys: Vec<String>,
        destination_type: DestinationType,
    ) -> anyhow::Result<CreateDestinationResponse> {
        let response = self
            .destination_client()
            .await?
            .create_destination(CreateDestinationRequest {
                organisation: organisation.to_string(),
                name: name.to_string(),
                environment: environment.to_string(),
                metadata,
                sensitive_keys,
                r#type: Some(destination_type.into()),
            })
            .await
            .map_err(grpc_err)
            .context("create destination (grpc)")?;

        Ok(response.into_inner())
    }

    pub async fn update_destination(
        &self,
        organisation: &str,
        name: &str,
        metadata: HashMap<String, String>,
        sensitive_keys: Option<Vec<String>>,
        merge_metadata: bool,
    ) -> anyhow::Result<Vec<String>> {
        let response = self
            .destination_client()
            .await?
            .update_destination(UpdateDestinationRequest {
                name: name.to_string(),
                metadata,
                organisation: organisation.to_string(),
                set_sensitive_keys: sensitive_keys.is_some(),
                sensitive_keys: sensitive_keys.unwrap_or_default(),
                merge_metadata,
            })
            .await
            .map_err(grpc_err)
            .context("update destination (grpc)")?;

        Ok(response.into_inner().warnings)
    }

    pub async fn reveal_destination_metadata(
        &self,
        organisation: &str,
        name: &str,
        key: &str,
    ) -> anyhow::Result<String> {
        let response = self
            .destination_client()
            .await?
            .reveal_destination_metadata(RevealDestinationMetadataRequest {
                organisation: organisation.to_string(),
                name: name.to_string(),
                key: key.to_string(),
            })
            .await
            .map_err(grpc_err)
            .context("reveal destination metadata (grpc)")?;

        Ok(response.into_inner().value)
    }

    pub async fn delete_destination(&self, organisation: &str, name: &str) -> anyhow::Result<()> {
        self.destination_client()
            .await?
            .delete_destination(DeleteDestinationRequest {
                name: name.to_string(),
                organisation: organisation.to_string(),
            })
            .await
            .map_err(grpc_err)
            .context("delete destination (grpc)")?;

        Ok(())
    }

    pub async fn get_destination_states(
        &self,
        organisation: &str,
        project: Option<&str>,
    ) -> anyhow::Result<forest_grpc_interface::GetDestinationStatesResponse> {
        let mut client = self.release_client().await?;
        let resp = client
            .get_destination_states(GetDestinationStatesRequest {
                organisation: organisation.to_string(),
                project: project.map(|p| p.to_string()),
            })
            .await
            .map_err(grpc_err)
            .context("get destination states (grpc)")?;

        Ok(resp.into_inner())
    }

    pub async fn check_drift(
        &self,
        organisation: &str,
        project: &str,
        environment: &str,
        destination: Option<&str>,
    ) -> anyhow::Result<forest_grpc_interface::CheckDriftResponse> {
        let mut client = self.release_client().await?;
        let resp = client
            .check_drift(forest_grpc_interface::CheckDriftRequest {
                project: Some(forest_grpc_interface::Project {
                    organisation: organisation.to_string(),
                    project: project.to_string(),
                    ..Default::default()
                }),
                environment: environment.to_string(),
                destination: destination.unwrap_or_default().to_string(),
            })
            .await
            .map_err(grpc_err)
            .context("check drift (grpc)")?;
        Ok(resp.into_inner())
    }

    pub async fn get_plan_output(
        &self,
        release_intent_id: Uuid,
        stage_id: &str,
    ) -> anyhow::Result<forest_grpc_interface::GetPlanOutputResponse> {
        let mut client = self.release_client().await?;
        let resp = client
            .get_plan_output(forest_grpc_interface::GetPlanOutputRequest {
                release_intent_id: release_intent_id.to_string(),
                stage_id: stage_id.to_string(),
            })
            .await
            .map_err(grpc_err)
            .context("get plan output (grpc)")?;
        Ok(resp.into_inner())
    }

    pub async fn list_signals(
        &self,
        release_intent_id: Uuid,
    ) -> anyhow::Result<Vec<forest_grpc_interface::Signal>> {
        let channel = self.auth_channel(self.channel().await?);
        let mut client =
            forest_grpc_interface::signal_service_client::SignalServiceClient::new(channel);
        let resp = client
            .list_signals(forest_grpc_interface::ListSignalsRequest {
                release_intent_id: release_intent_id.to_string(),
            })
            .await
            .map_err(grpc_err)
            .context("list signals (grpc)")?;
        Ok(resp.into_inner().signals)
    }

    pub async fn approve_plan_stage(
        &self,
        release_intent_id: Uuid,
        stage_id: &str,
    ) -> anyhow::Result<Option<String>> {
        let mut client = self.release_client().await?;
        let response = client
            .approve_plan_stage(forest_grpc_interface::ApprovePlanStageRequest {
                release_intent_id: release_intent_id.to_string(),
                stage_id: stage_id.to_string(),
            })
            .await
            .map_err(grpc_err)
            .context("approve plan stage (grpc)")?;
        Ok(response.into_inner().projection_receipt)
    }

    pub async fn reject_plan_stage(
        &self,
        release_intent_id: Uuid,
        stage_id: &str,
        reason: Option<&str>,
    ) -> anyhow::Result<Option<String>> {
        let mut client = self.release_client().await?;
        let response = client
            .reject_plan_stage(forest_grpc_interface::RejectPlanStageRequest {
                release_intent_id: release_intent_id.to_string(),
                stage_id: stage_id.to_string(),
                reason: reason.map(|r| r.to_string()),
            })
            .await
            .map_err(grpc_err)
            .context("reject plan stage (grpc)")?;
        Ok(response.into_inner().projection_receipt)
    }

    /// Destinations cancelled, then destinations left running.
    pub async fn cancel_release(
        &self,
        release_intent_id: Uuid,
        reason: Option<&str>,
    ) -> anyhow::Result<(Vec<String>, Vec<String>)> {
        let mut client = self.release_client().await?;
        let response = client
            .cancel_release(forest_grpc_interface::CancelReleaseRequest {
                release_intent_id: release_intent_id.to_string(),
                reason: reason.map(|r| r.to_string()),
            })
            .await
            .map_err(grpc_err)
            .context("cancel release (grpc)")?
            .into_inner();
        Ok((response.cancelled, response.running))
    }

    pub async fn watch_release<F>(
        &self,
        release_intent_id: Uuid,
        mode: release_watch::WatchMode,
        mut progress: release_watch::ReleaseProgress,
        mut on_event: F,
    ) -> anyhow::Result<WatchOutcome>
    where
        F: FnMut(&forest_grpc_interface::WaitReleaseEvent, &release_watch::ReleaseProgress),
    {
        use futures::StreamExt;

        let mut client = self.release_client().await?;

        let response = client
            .wait_release(forest_grpc_interface::WaitReleaseRequest {
                release_intent_id: release_intent_id.to_string(),
            })
            .await
            .map_err(grpc_err)
            .context("wait_release (grpc)")?;

        let mut stream = response.into_inner();
        let mut final_statuses: HashMap<String, forest_models::ReleaseStatus> = HashMap::new();

        let end = loop {
            let next = match release_watch::stop_on_quiet(mode, &progress) {
                Some(quiet_end) => {
                    match tokio::time::timeout(release_watch::QUIET_GAP, stream.next()).await {
                        Ok(next) => next,
                        Err(_elapsed) => break quiet_end,
                    }
                }
                None => stream.next().await,
            };

            let Some(event) = next else {
                break release_watch::WatchEnd::Terminal;
            };
            let event = event.map_err(grpc_err).context("stream error")?;

            if let Some(forest_grpc_interface::wait_release_event::Event::StatusUpdate(status)) =
                &event.event
            {
                let release_status: forest_models::ReleaseStatus = status
                    .status
                    .parse()
                    .map_err(|e| anyhow::anyhow!("{}", e))?;
                final_statuses.insert(status.destination.clone(), release_status);
            }

            progress.observe(&event);
            on_event(&event, &progress);

            if let Some(end) = release_watch::stop_after_event(mode, &progress) {
                break end;
            }
        };

        let destinations: Vec<WaitReleaseDestinationResult> = final_statuses
            .into_iter()
            .map(|(dest, status)| WaitReleaseDestinationResult {
                destination: dest,
                status,
            })
            .collect();

        Ok(WatchOutcome {
            result: WaitReleaseResult { destinations },
            end,
            progress,
        })
    }

    pub async fn get_release_intent_states(
        &self,
        organisation: &str,
        project: Option<&str>,
        include_completed: bool,
    ) -> anyhow::Result<forest_grpc_interface::GetReleaseIntentStatesResponse> {
        self.get_release_intent_states_filtered(organisation, project, include_completed, false)
            .await
    }

    /// An older server ignores `exclude_previews` and returns previews too.
    pub async fn get_release_intent_states_filtered(
        &self,
        organisation: &str,
        project: Option<&str>,
        include_completed: bool,
        exclude_previews: bool,
    ) -> anyhow::Result<forest_grpc_interface::GetReleaseIntentStatesResponse> {
        let mut client = self.release_client().await?;
        let resp = client
            .get_release_intent_states(forest_grpc_interface::GetReleaseIntentStatesRequest {
                organisation: organisation.to_string(),
                project: project.map(|p| p.to_string()),
                include_completed,
                exclude_previews,
            })
            .await
            .map_err(grpc_err)
            .context("get release intent states (grpc)")?;

        Ok(resp.into_inner())
    }

    pub async fn list_environments(&self, organisation: &str) -> anyhow::Result<Vec<Environment>> {
        let mut client = self.environment_client().await?;
        let resp = client
            .list_environments(ListEnvironmentsRequest {
                organisation: organisation.to_string(),
            })
            .await
            .map_err(grpc_err)
            .context("list environments (grpc)")?;

        Ok(resp.into_inner().environments)
    }

    pub async fn create_environment(
        &self,
        organisation: &str,
        name: &str,
        description: Option<&str>,
        sort_order: i32,
    ) -> anyhow::Result<Environment> {
        let mut client = self.environment_client().await?;
        let resp = client
            .create_environment(CreateEnvironmentRequest {
                organisation: organisation.to_string(),
                name: name.to_string(),
                description: description.map(|s| s.to_string()),
                sort_order,
            })
            .await
            .map_err(grpc_err)
            .context("create environment (grpc)")?;

        resp.into_inner()
            .environment
            .ok_or_else(|| anyhow::anyhow!("no environment in response"))
    }

    pub async fn get_environment(
        &self,
        organisation: &str,
        name: &str,
    ) -> anyhow::Result<Environment> {
        let mut client = self.environment_client().await?;
        let resp = client
            .get_environment(GetEnvironmentRequest {
                identifier: Some(get_environment_request::Identifier::Lookup(
                    EnvironmentLookup {
                        organisation: organisation.to_string(),
                        name: name.to_string(),
                    },
                )),
            })
            .await
            .map_err(grpc_err)
            .context("get environment (grpc)")?;

        resp.into_inner()
            .environment
            .ok_or_else(|| anyhow::anyhow!("environment not found"))
    }

    pub async fn update_environment(
        &self,
        id: &str,
        description: Option<&str>,
        sort_order: Option<i32>,
    ) -> anyhow::Result<Environment> {
        let mut client = self.environment_client().await?;
        let resp = client
            .update_environment(UpdateEnvironmentRequest {
                id: id.to_string(),
                description: description.map(|s| s.to_string()),
                sort_order,
            })
            .await
            .map_err(grpc_err)
            .context("update environment (grpc)")?;

        resp.into_inner()
            .environment
            .ok_or_else(|| anyhow::anyhow!("no environment in response"))
    }

    pub async fn delete_environment(&self, id: &str) -> anyhow::Result<()> {
        self.environment_client()
            .await?
            .delete_environment(DeleteEnvironmentRequest { id: id.to_string() })
            .await
            .map_err(grpc_err)
            .context("delete environment (grpc)")?;

        Ok(())
    }

    async fn trigger_client(
        &self,
    ) -> anyhow::Result<TriggerServiceClient<AuthMiddleware<Channel>>> {
        let client = self
            .trigger_client
            .get_or_try_init(move || async move {
                let channel = self.auth_channel(self.channel().await?);
                Ok::<_, anyhow::Error>(TriggerServiceClient::new(channel))
            })
            .await?;

        Ok(client.clone())
    }

    pub async fn create_trigger(
        &self,
        organisation: &str,
        project: &str,
        name: &str,
        branch_pattern: Option<String>,
        title_pattern: Option<String>,
        author_pattern: Option<String>,
        commit_message_pattern: Option<String>,
        source_type_pattern: Option<String>,
        target_environments: Vec<String>,
        target_destinations: Vec<String>,
        force_release: bool,
        use_pipeline: bool,
    ) -> anyhow::Result<Trigger> {
        let mut client = self.trigger_client().await?;
        let resp = client
            .create_trigger(CreateTriggerRequest {
                project: Some(Project {
                    organisation: organisation.to_string(),
                    project: project.to_string(),
                    readme: String::new(),
                    description: String::new(),
                    metadata: Some(Default::default()),
                }),
                name: name.to_string(),
                branch_pattern,
                title_pattern,
                author_pattern,
                commit_message_pattern,
                source_type_pattern,
                target_environments,
                target_destinations,
                force_release,
                use_pipeline,
            })
            .await
            .map_err(grpc_err)
            .context("create trigger (grpc)")?;

        resp.into_inner()
            .trigger
            .ok_or_else(|| anyhow::anyhow!("no trigger in response"))
    }

    pub async fn update_trigger(
        &self,
        organisation: &str,
        project: &str,
        name: &str,
        enabled: Option<bool>,
        branch_pattern: Option<String>,
        title_pattern: Option<String>,
        author_pattern: Option<String>,
        commit_message_pattern: Option<String>,
        source_type_pattern: Option<String>,
        target_environments: Vec<String>,
        target_destinations: Vec<String>,
        force_release: Option<bool>,
        use_pipeline: Option<bool>,
    ) -> anyhow::Result<Trigger> {
        let mut client = self.trigger_client().await?;
        let resp = client
            .update_trigger(UpdateTriggerRequest {
                project: Some(Project {
                    organisation: organisation.to_string(),
                    project: project.to_string(),
                    readme: String::new(),
                    description: String::new(),
                    metadata: Some(Default::default()),
                }),
                name: name.to_string(),
                enabled,
                branch_pattern,
                title_pattern,
                author_pattern,
                commit_message_pattern,
                source_type_pattern,
                target_environments,
                target_destinations,
                force_release,
                use_pipeline,
            })
            .await
            .map_err(grpc_err)
            .context("update trigger (grpc)")?;

        resp.into_inner()
            .trigger
            .ok_or_else(|| anyhow::anyhow!("no trigger in response"))
    }

    pub async fn delete_trigger(
        &self,
        organisation: &str,
        project: &str,
        name: &str,
    ) -> anyhow::Result<()> {
        let mut client = self.trigger_client().await?;
        client
            .delete_trigger(DeleteTriggerRequest {
                project: Some(Project {
                    organisation: organisation.to_string(),
                    project: project.to_string(),
                    readme: String::new(),
                    description: String::new(),
                    metadata: Some(Default::default()),
                }),
                name: name.to_string(),
            })
            .await
            .map_err(grpc_err)
            .context("delete trigger (grpc)")?;

        Ok(())
    }

    pub async fn list_triggers(
        &self,
        organisation: &str,
        project: &str,
    ) -> anyhow::Result<Vec<Trigger>> {
        let mut client = self.trigger_client().await?;
        let resp = client
            .list_triggers(ListTriggersRequest {
                project: Some(Project {
                    organisation: organisation.to_string(),
                    project: project.to_string(),
                    readme: String::new(),
                    description: String::new(),
                    metadata: Some(Default::default()),
                }),
            })
            .await
            .map_err(grpc_err)
            .context("list triggers (grpc)")?;

        Ok(resp.into_inner().triggers)
    }

    async fn policy_client(&self) -> anyhow::Result<PolicyServiceClient<AuthMiddleware<Channel>>> {
        let client = self
            .policy_client
            .get_or_try_init(move || async move {
                let channel = self.auth_channel(self.channel().await?);
                Ok::<_, anyhow::Error>(PolicyServiceClient::new(channel))
            })
            .await?;

        Ok(client.clone())
    }

    pub async fn create_policy(
        &self,
        organisation: &str,
        project: &str,
        name: &str,
        policy_type: i32,
        config: Option<create_policy_request::Config>,
    ) -> anyhow::Result<Policy> {
        let mut client = self.policy_client().await?;
        let resp = client
            .create_policy(CreatePolicyRequest {
                project: Some(Project {
                    organisation: organisation.to_string(),
                    project: project.to_string(),
                    readme: String::new(),
                    description: String::new(),
                    metadata: Some(Default::default()),
                }),
                name: name.to_string(),
                policy_type,
                config,
            })
            .await
            .map_err(grpc_err)
            .context("create policy (grpc)")?;

        resp.into_inner()
            .policy
            .ok_or_else(|| anyhow::anyhow!("no policy in response"))
    }

    pub async fn update_policy(
        &self,
        organisation: &str,
        project: &str,
        name: &str,
        enabled: Option<bool>,
        config: Option<update_policy_request::Config>,
    ) -> anyhow::Result<Policy> {
        let mut client = self.policy_client().await?;
        let resp = client
            .update_policy(UpdatePolicyRequest {
                project: Some(Project {
                    organisation: organisation.to_string(),
                    project: project.to_string(),
                    readme: String::new(),
                    description: String::new(),
                    metadata: Some(Default::default()),
                }),
                name: name.to_string(),
                enabled,
                config,
            })
            .await
            .map_err(grpc_err)
            .context("update policy (grpc)")?;

        resp.into_inner()
            .policy
            .ok_or_else(|| anyhow::anyhow!("no policy in response"))
    }

    pub async fn delete_policy(
        &self,
        organisation: &str,
        project: &str,
        name: &str,
    ) -> anyhow::Result<()> {
        let mut client = self.policy_client().await?;
        client
            .delete_policy(DeletePolicyRequest {
                project: Some(Project {
                    organisation: organisation.to_string(),
                    project: project.to_string(),
                    readme: String::new(),
                    description: String::new(),
                    metadata: Some(Default::default()),
                }),
                name: name.to_string(),
            })
            .await
            .map_err(grpc_err)
            .context("delete policy (grpc)")?;

        Ok(())
    }

    pub async fn list_policies(
        &self,
        organisation: &str,
        project: &str,
    ) -> anyhow::Result<Vec<Policy>> {
        let mut client = self.policy_client().await?;
        let resp = client
            .list_policies(ListPoliciesRequest {
                project: Some(Project {
                    organisation: organisation.to_string(),
                    project: project.to_string(),
                    readme: String::new(),
                    description: String::new(),
                    metadata: Some(Default::default()),
                }),
            })
            .await
            .map_err(grpc_err)
            .context("list policies (grpc)")?;

        Ok(resp.into_inner().policies)
    }

    pub async fn evaluate_policies(
        &self,
        organisation: &str,
        project: &str,
        target_environment: &str,
        branch: Option<String>,
    ) -> anyhow::Result<EvaluatePoliciesResponse> {
        let mut client = self.policy_client().await?;
        let resp = client
            .evaluate_policies(EvaluatePoliciesRequest {
                project: Some(Project {
                    organisation: organisation.to_string(),
                    project: project.to_string(),
                    readme: String::new(),
                    description: String::new(),
                    metadata: Some(Default::default()),
                }),
                target_environment: target_environment.to_string(),
                branch,
                release_intent_id: None,
            })
            .await
            .map_err(grpc_err)
            .context("evaluate policies (grpc)")?;

        Ok(resp.into_inner())
    }

    async fn release_pipeline_client(
        &self,
    ) -> anyhow::Result<ReleasePipelineServiceClient<AuthMiddleware<Channel>>> {
        let client = self
            .release_pipeline_client
            .get_or_try_init(move || async move {
                let channel = self.auth_channel(self.channel().await?);
                Ok::<_, anyhow::Error>(ReleasePipelineServiceClient::new(channel))
            })
            .await?;

        Ok(client.clone())
    }

    pub async fn create_release_pipeline(
        &self,
        organisation: &str,
        project: &str,
        name: &str,
        stages: Vec<PipelineStage>,
    ) -> anyhow::Result<ReleasePipeline> {
        let mut client = self.release_pipeline_client().await?;
        let resp = client
            .create_release_pipeline(CreateReleasePipelineRequest {
                project: Some(Project {
                    organisation: organisation.to_string(),
                    project: project.to_string(),
                    readme: String::new(),
                    description: String::new(),
                    metadata: Some(Default::default()),
                }),
                name: name.to_string(),
                stages,
            })
            .await
            .map_err(grpc_err)
            .context("create release pipeline (grpc)")?;

        resp.into_inner()
            .pipeline
            .ok_or_else(|| anyhow::anyhow!("no pipeline in response"))
    }

    pub async fn update_release_pipeline(
        &self,
        organisation: &str,
        project: &str,
        name: &str,
        enabled: Option<bool>,
        stages: Option<Vec<PipelineStage>>,
    ) -> anyhow::Result<ReleasePipeline> {
        let mut client = self.release_pipeline_client().await?;
        let (update_stages, stage_list) = match stages {
            Some(s) => (true, s),
            None => (false, Vec::new()),
        };
        let resp = client
            .update_release_pipeline(UpdateReleasePipelineRequest {
                project: Some(Project {
                    organisation: organisation.to_string(),
                    project: project.to_string(),
                    readme: String::new(),
                    description: String::new(),
                    metadata: Some(Default::default()),
                }),
                name: name.to_string(),
                enabled,
                stages: stage_list,
                update_stages,
            })
            .await
            .map_err(grpc_err)
            .context("update release pipeline (grpc)")?;

        resp.into_inner()
            .pipeline
            .ok_or_else(|| anyhow::anyhow!("no pipeline in response"))
    }

    pub async fn delete_release_pipeline(
        &self,
        organisation: &str,
        project: &str,
        name: &str,
    ) -> anyhow::Result<()> {
        let mut client = self.release_pipeline_client().await?;
        client
            .delete_release_pipeline(DeleteReleasePipelineRequest {
                project: Some(Project {
                    organisation: organisation.to_string(),
                    project: project.to_string(),
                    readme: String::new(),
                    description: String::new(),
                    metadata: Some(Default::default()),
                }),
                name: name.to_string(),
            })
            .await
            .map_err(grpc_err)
            .context("delete release pipeline (grpc)")?;

        Ok(())
    }

    pub async fn list_release_pipelines(
        &self,
        organisation: &str,
        project: &str,
    ) -> anyhow::Result<Vec<ReleasePipeline>> {
        let mut client = self.release_pipeline_client().await?;
        let resp = client
            .list_release_pipelines(ListReleasePipelinesRequest {
                project: Some(Project {
                    organisation: organisation.to_string(),
                    project: project.to_string(),
                    readme: String::new(),
                    description: String::new(),
                    metadata: Some(Default::default()),
                }),
            })
            .await
            .map_err(grpc_err)
            .context("list release pipelines (grpc)")?;

        Ok(resp.into_inner().pipelines)
    }

    pub async fn listen_notifications(
        &self,
        organisation: Option<&str>,
        project: Option<&str>,
    ) -> anyhow::Result<tonic::codec::Streaming<Notification>> {
        let mut client = self.notification_client().await?;

        let resp = client
            .listen_notifications(ListenNotificationsRequest {
                organisation: organisation.map(|s| s.into()),
                project: project.map(|s| s.into()),
            })
            .await
            .map_err(grpc_err)
            .context("listen notifications (grpc)")?;

        Ok(resp.into_inner())
    }

    pub async fn list_notifications(
        &self,
        page_size: i32,
        page_token: &str,
        organisation: Option<&str>,
        project: Option<&str>,
    ) -> anyhow::Result<ListNotificationsResponse> {
        let mut client = self.notification_client().await?;

        let resp = client
            .list_notifications(ListNotificationsRequest {
                page_size,
                page_token: page_token.into(),
                organisation: organisation.map(|s| s.into()),
                project: project.map(|s| s.into()),
            })
            .await
            .map_err(grpc_err)
            .context("list notifications (grpc)")?;

        Ok(resp.into_inner())
    }

    pub async fn get_notification_preferences(
        &self,
    ) -> anyhow::Result<Vec<NotificationPreference>> {
        let mut client = self.notification_client().await?;

        let resp = client
            .get_notification_preferences(GetNotificationPreferencesRequest {})
            .await
            .map_err(grpc_err)
            .context("get notification preferences (grpc)")?;

        Ok(resp.into_inner().preferences)
    }

    pub async fn set_notification_preference(
        &self,
        notification_type: NotificationType,
        channel: NotificationChannel,
        enabled: bool,
    ) -> anyhow::Result<Option<NotificationPreference>> {
        let mut client = self.notification_client().await?;

        let resp = client
            .set_notification_preference(SetNotificationPreferenceRequest {
                notification_type: notification_type.into(),
                channel: channel.into(),
                enabled,
            })
            .await
            .map_err(grpc_err)
            .context("set notification preference (grpc)")?;

        Ok(resp.into_inner().preference)
    }

    async fn event_client(&self) -> anyhow::Result<EventServiceClient<AuthMiddleware<Channel>>> {
        let client = self
            .event_client
            .get_or_try_init(move || async move {
                let channel = self.auth_channel(self.channel().await?);
                Ok::<_, anyhow::Error>(EventServiceClient::new(channel))
            })
            .await?;

        Ok(client.clone())
    }

    pub async fn subscribe_events(
        &self,
        organisation: &str,
        project: Option<&str>,
        resource_types: Vec<String>,
        actions: Vec<String>,
        since_sequence: i64,
    ) -> anyhow::Result<tonic::codec::Streaming<OrgEvent>> {
        let mut client = self.event_client().await?;

        let resp = client
            .subscribe(SubscribeEventsRequest {
                organisation: organisation.to_string(),
                project: project.unwrap_or_default().to_string(),
                resource_types,
                actions,
                since_sequence,
            })
            .await
            .map_err(grpc_err)
            .context("subscribe events (grpc)")?;

        Ok(resp.into_inner())
    }

    pub async fn subscribe_durable(
        &self,
        organisation: &str,
        subscription_name: &str,
    ) -> anyhow::Result<tonic::codec::Streaming<OrgEvent>> {
        let mut client = self.event_client().await?;

        let resp = client
            .subscribe_durable(SubscribeDurableRequest {
                organisation: organisation.to_string(),
                subscription_name: subscription_name.to_string(),
            })
            .await
            .map_err(grpc_err)
            .context("subscribe durable (grpc)")?;

        Ok(resp.into_inner())
    }

    pub async fn acknowledge_events(
        &self,
        organisation: &str,
        subscription_name: &str,
        sequence: i64,
    ) -> anyhow::Result<i64> {
        let mut client = self.event_client().await?;

        let resp = client
            .acknowledge_events(AcknowledgeEventsRequest {
                organisation: organisation.to_string(),
                subscription_name: subscription_name.to_string(),
                sequence,
            })
            .await
            .map_err(grpc_err)
            .context("acknowledge events (grpc)")?;

        Ok(resp.into_inner().cursor)
    }

    async fn event_subscription_client(
        &self,
    ) -> anyhow::Result<EventSubscriptionServiceClient<AuthMiddleware<Channel>>> {
        let channel = self.auth_channel(self.channel().await?);
        Ok(EventSubscriptionServiceClient::new(channel))
    }

    pub async fn create_event_subscription(
        &self,
        organisation: &str,
        name: &str,
        resource_types: Vec<String>,
        actions: Vec<String>,
        projects: Vec<String>,
    ) -> anyhow::Result<EventSubscription> {
        let mut client = self.event_subscription_client().await?;

        let resp = client
            .create_event_subscription(CreateEventSubscriptionRequest {
                organisation: organisation.to_string(),
                name: name.to_string(),
                resource_types,
                actions,
                projects,
                from_latest: false,
            })
            .await
            .map_err(grpc_err)
            .context("create event subscription (grpc)")?;

        resp.into_inner()
            .subscription
            .ok_or_else(|| anyhow::anyhow!("no subscription in response"))
    }

    pub async fn list_event_subscriptions(
        &self,
        organisation: &str,
    ) -> anyhow::Result<Vec<EventSubscription>> {
        let mut client = self.event_subscription_client().await?;

        let resp = client
            .list_event_subscriptions(ListEventSubscriptionsRequest {
                organisation: organisation.to_string(),
            })
            .await
            .map_err(grpc_err)
            .context("list event subscriptions (grpc)")?;

        Ok(resp.into_inner().subscriptions)
    }

    pub async fn delete_event_subscription(
        &self,
        organisation: &str,
        name: &str,
    ) -> anyhow::Result<()> {
        let mut client = self.event_subscription_client().await?;

        client
            .delete_event_subscription(DeleteEventSubscriptionRequest {
                organisation: organisation.to_string(),
                name: name.to_string(),
            })
            .await
            .map_err(grpc_err)
            .context("delete event subscription (grpc)")?;

        Ok(())
    }
}

pub enum GetProjectsQuery {
    Organisation(OrganisationName),
}

pub struct ValidateReleaseResult {
    pub release_intent_id: Uuid,
    pub release_id: String,
    pub valid: bool,
    pub error_count: u32,
    pub warning_count: u32,
    pub error_message: Option<String>,
}

pub struct ReleaseResult {
    pub projection_receipt: Option<String>,
    pub release_intent_id: Uuid,
    pub releases: Vec<ReleaseIntentInfo>,
}

pub struct ReleaseIntentInfo {
    pub destination: String,
    pub environment: String,
}

pub struct WaitReleaseResult {
    pub destinations: Vec<WaitReleaseDestinationResult>,
}

pub struct WatchOutcome {
    pub result: WaitReleaseResult,
    pub end: release_watch::WatchEnd,
    pub progress: release_watch::ReleaseProgress,
}

impl WaitReleaseResult {
    pub fn all_succeeded(&self) -> bool {
        self.destinations.iter().all(|d| d.status.is_success())
    }

    pub fn any_failed(&self) -> bool {
        self.destinations.iter().any(|d| d.status.is_failure())
    }
}

pub struct WaitReleaseDestinationResult {
    pub destination: String,
    pub status: forest_models::ReleaseStatus,
}

#[derive(Clone, Debug)]
pub struct UploadContext {
    context_id: uuid::Uuid,
}

impl From<UploadContext> for String {
    fn from(value: UploadContext) -> Self {
        value.context_id.to_string()
    }
}

impl From<&UploadContext> for String {
    fn from(value: &UploadContext) -> Self {
        value.context_id.to_string()
    }
}

pub trait GrpcClientState {
    fn grpc_client(&self) -> GrpcClient;
}

impl GrpcClientState for State {
    fn grpc_client(&self) -> GrpcClient {
        static GRPC: OnceLock<GrpcClient> = OnceLock::new();

        GRPC.get_or_init(move || {
            tracing::trace!("creating grpc client");

            let host = if let Some(s) = self.config.forest_server.clone().filter(|s| !s.is_empty())
            {
                s
            } else {
                match crate::contexts::ContextStore::from_env().and_then(|store| {
                    crate::contexts::resolve_server_target(
                        None,
                        self.config.context.as_deref(),
                        &store,
                    )
                }) {
                    Ok(target) => target.server,
                    Err(e) => {
                        tracing::warn!("resolving context server url: {e:#}");
                        String::new()
                    }
                }
            };

            GrpcClient {
                host,
                auth_middleware_layer: self.auth_interceptor(),

                channel: OnceCell::const_new(),
                registry_client: OnceCell::const_new(),
                artifact_client: OnceCell::const_new(),
                release_client: OnceCell::const_new(),
                destination_client: OnceCell::const_new(),
                secret_client: OnceCell::const_new(),
                policy_script_client: OnceCell::const_new(),
                organisation_client: OnceCell::const_new(),
                oauth_apps_client: OnceCell::const_new(),
                users_client: OnceCell::const_new(),
                auth_users_client: OnceCell::const_new(),
                notification_client: OnceCell::const_new(),
                environment_client: OnceCell::const_new(),
                trigger_client: OnceCell::const_new(),
                policy_client: OnceCell::const_new(),
                release_pipeline_client: OnceCell::const_new(),
                event_client: OnceCell::const_new(),
                terraform_state_client: OnceCell::const_new(),
                download_streams: std::sync::Arc::new(tokio::sync::Semaphore::new(
                    self.config.max_downloads_in_flight(),
                )),
            }
        })
        .clone()
    }
}

pub struct UploadFileHandle {
    tx: Sender<UploadArtifactRequest>,
    handle: JoinHandle<Result<Response<UploadArtifactResponse>, anyhow::Error>>,
    staging_id: String,
}

impl From<crate::models::context::ArtifactContext> for forest_grpc_interface::ArtifactContext {
    fn from(value: crate::models::context::ArtifactContext) -> Self {
        Self {
            title: value.title,
            description: value.description,
            web: value.web,
            pr: value.pr,
        }
    }
}

impl From<crate::models::source::Source> for forest_grpc_interface::Source {
    fn from(value: crate::models::source::Source) -> Self {
        Self {
            user: value.username,
            email: value.email,
            user_id: value.user_id,
            source_type: value.source_type,
            run_url: value.run_url,
        }
    }
}

impl TryFrom<forest_grpc_interface::Artifact> for models::release_annotation::ReleaseAnnotation {
    type Error = anyhow::Error;

    fn try_from(value: forest_grpc_interface::Artifact) -> Result<Self, Self::Error> {
        Ok(Self {
            id: value.id.parse().context("id")?,
            artifact_id: value.artifact_id.parse().context("artifact id")?,
            slug: value.slug,
            metadata: value.metadata,
            source: value.source.context("source not found")?.into(),
            context: value.context.context("context not found")?.into(),
            reference: value.r#ref.map(|r| r.into()),
            destinations: value.destinations.into_iter().map(|d| d.into()).collect(),
            created_at: chrono::DateTime::parse_from_rfc3339(&value.created_at)
                .context("created_at")?
                .with_timezone(&chrono::Utc),
        })
    }
}

impl From<forest_grpc_interface::ArtifactDestination>
    for models::release_annotation::ReleaseDestination
{
    fn from(value: forest_grpc_interface::ArtifactDestination) -> Self {
        Self {
            name: value.name,
            environment: value.environment,
            type_organisation: value.type_organisation,
            type_name: value.type_name,
            type_version: value.type_version,
            status: value.status,
        }
    }
}

impl From<forest_grpc_interface::Source> for models::source::Source {
    fn from(value: forest_grpc_interface::Source) -> Self {
        Self {
            username: value.user,
            email: value.email,
            user_id: value.user_id,
            source_type: value.source_type,
            run_url: value.run_url,
        }
    }
}

impl From<forest_grpc_interface::ArtifactContext> for models::context::ArtifactContext {
    fn from(value: forest_grpc_interface::ArtifactContext) -> Self {
        Self {
            title: value.title,
            description: value.description,
            web: value.web,
            pr: value.pr,
        }
    }
}

impl From<crate::models::project::Project> for forest_grpc_interface::Project {
    fn from(value: crate::models::project::Project) -> Self {
        Self {
            organisation: value.organisation,
            project: value.project,
            readme: String::new(),
            description: String::new(),
            metadata: Some(Default::default()),
        }
    }
}
impl From<forest_grpc_interface::Project> for crate::models::project::Project {
    fn from(value: forest_grpc_interface::Project) -> Self {
        Self {
            organisation: value.organisation,
            project: value.project,
        }
    }
}

impl From<forest_grpc_interface::Ref> for crate::models::reference::Reference {
    fn from(value: forest_grpc_interface::Ref) -> Self {
        Self {
            commit_sha: value.commit_sha,
            commit_branch: value.branch,
            commit_message: value.commit_message,
            version: value.version,
            repo_url: value.repo_url,
        }
    }
}
impl From<crate::models::reference::Reference> for forest_grpc_interface::Ref {
    fn from(value: crate::models::reference::Reference) -> Self {
        Self {
            commit_sha: value.commit_sha,
            branch: value.commit_branch,
            commit_message: value.commit_message,
            version: value.version,
            repo_url: value.repo_url,
        }
    }
}

/// Secret settings to send; `None` leaves one as it is on the server.
#[derive(Debug, Default, Clone)]
pub struct SecretSettingsRequest {
    pub description: Option<String>,
    /// 0 clears the interval.
    pub rotate_after_days: Option<u32>,
    /// An empty list allows any use within the organisation.
    pub use_policy: Option<Vec<String>>,
}
