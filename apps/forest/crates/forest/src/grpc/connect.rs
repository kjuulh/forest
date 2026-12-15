use std::time::Duration;

use anyhow::Context;
use connectrpc::{
    Protocol,
    client::{ClientBody, ClientConfig, ClientTransport},
};
use forest_release_intents_proto::forest::v1 as wire;
use futures::future::BoxFuture;
use http::{Request, Response};
use tonic::{body::Body, transport::Channel};
use tower::ServiceExt;

use super::{GrpcClient, interceptor::AuthMiddleware};

#[derive(Clone)]
pub(super) struct ConnectTransport(AuthMiddleware<Channel>);

#[derive(Debug, thiserror::Error)]
#[error(transparent)]
pub(super) struct TransportError(Box<dyn std::error::Error + Send + Sync>);

impl ClientTransport for ConnectTransport {
    type ResponseBody = Body;
    type Error = TransportError;

    fn send(
        &self,
        req: Request<ClientBody>,
    ) -> BoxFuture<'static, Result<Response<Body>, TransportError>> {
        let pending = self.0.clone().oneshot(req.map(Body::new));
        Box::pin(async move { pending.await.map_err(TransportError) })
    }
}

impl GrpcClient {
    pub(super) async fn connect_transport(
        &self,
        max_message_size: usize,
    ) -> anyhow::Result<(ConnectTransport, ClientConfig)> {
        let transport = ConnectTransport(self.auth_channel(self.channel().await?));
        let config = ClientConfig::new(self.host.parse()?)
            .with_protocol(Protocol::Grpc)
            .with_default_timeout(Duration::from_secs(10))
            .with_default_max_message_size(max_message_size);
        Ok((transport, config))
    }

    async fn projection_settings(
        &self,
    ) -> anyhow::Result<wire::ProjectionSettingsServiceClient<ConnectTransport>> {
        let (transport, config) = self.connect_transport(8 * 1024).await?;
        Ok(wire::ProjectionSettingsServiceClient::new(transport, config))
    }

    pub(crate) async fn get_projection_settings(&self) -> anyhow::Result<wire::ProjectionSettings> {
        self.projection_settings()
            .await?
            .get_projection_settings(wire::GetProjectionSettingsRequest::default())
            .await
            .context("get projection settings")?
            .into_owned()
            .settings
            .into_option()
            .context("response did not include projection settings")
    }

    pub(crate) async fn set_projection_settings(
        &self,
        request: wire::SetProjectionSettingsRequest,
    ) -> anyhow::Result<wire::ProjectionSettings> {
        self.projection_settings()
            .await?
            .set_projection_settings(request)
            .await
            .context("set projection settings")?
            .into_owned()
            .settings
            .into_option()
            .context("response did not include projection settings")
    }
}
