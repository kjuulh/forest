use std::time::Duration;

use anyhow::Context;
use connectrpc::{
    ErrorCode, Protocol,
    client::{ClientBody, ClientConfig, ClientTransport},
};
use forest_release_intents_proto::forest::v1 as wire;
use futures::future::BoxFuture;
use http::{Request, Response};
use tonic::{body::Body, transport::Channel};
use tower::ServiceExt;

use super::{GrpcClient, interceptor::AuthMiddleware};

#[derive(Clone)]
struct ReleaseReadsTransport(AuthMiddleware<Channel>);

#[derive(Debug, thiserror::Error)]
#[error(transparent)]
struct TransportError(Box<dyn std::error::Error + Send + Sync>);

impl ClientTransport for ReleaseReadsTransport {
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
    async fn release_reads(
        &self,
    ) -> anyhow::Result<wire::ReleaseIntentServiceClient<ReleaseReadsTransport>> {
        let transport = ReleaseReadsTransport(self.auth_channel(self.channel().await?));
        let config = ClientConfig::new(self.host.parse()?)
            .with_protocol(Protocol::Grpc)
            .with_default_timeout(Duration::from_secs(10))
            .with_default_max_message_size(1024 * 1024);
        Ok(wire::ReleaseIntentServiceClient::new(transport, config))
    }

    pub(crate) async fn wait_for_release_projection(
        &self,
        request: wire::WatchReleaseIntentRequest,
    ) -> anyhow::Result<()> {
        match self
            .release_reads()
            .await?
            .watch_release_intent(request)
            .await
        {
            Ok(_) => Ok(()),
            Err(error) if error.code == ErrorCode::Unimplemented => {
                Err(error).context("this server does not support release show --watch")
            }
            Err(error) => Err(error).context("wait for release display update"),
        }
    }

    pub(crate) async fn list_release_intents(
        &self,
        request: wire::ListReleaseIntentsRequest,
    ) -> anyhow::Result<Option<wire::ListReleaseIntentsResponse>> {
        match self
            .release_reads()
            .await?
            .list_release_intents(request)
            .await
        {
            Ok(response) => Ok(Some(response.into_owned())),
            Err(error) if error.code == ErrorCode::Unimplemented => Ok(None),
            Err(error) => Err(error).context("list release intents"),
        }
    }

    pub(crate) async fn get_release_intent(
        &self,
        mut request: wire::GetReleaseIntentRequest,
    ) -> anyhow::Result<Option<wire::GetReleaseIntentResponse>> {
        use wire::get_release_intent_request::{Continuation, Identifier};

        let client = self.release_reads().await?;
        let mut result = match client.get_release_intent(request.clone()).await {
            Ok(response) => response.into_owned(),
            Err(error) if error.code == ErrorCode::Unimplemented => return Ok(None),
            Err(error) => return Err(error).context("get release intent"),
        };
        request.identifier = Some(Identifier::Id(result.intent.id.clone()));
        let mut stage_token = std::mem::take(&mut result.next_stage_page_token);
        let mut step_token = std::mem::take(&mut result.next_step_page_token);
        while !stage_token.is_empty() {
            request.continuation = Some(Continuation::StagePageToken(std::mem::take(
                &mut stage_token,
            )));
            let page = client
                .get_release_intent(request.clone())
                .await
                .context("read release stages")?
                .into_owned();
            stage_token = page.next_stage_page_token;
            result.stages.extend(page.stages);
        }
        while !step_token.is_empty() {
            request.continuation =
                Some(Continuation::StepPageToken(std::mem::take(&mut step_token)));
            let page = client
                .get_release_intent(request.clone())
                .await
                .context("read release steps")?
                .into_owned();
            step_token = page.next_step_page_token;
            result.steps.extend(page.steps);
        }
        Ok(Some(result))
    }
}
