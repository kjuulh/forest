use std::{
    convert::Infallible,
    future::Future,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
    time::Duration,
};

use connectrpc::{
    ConnectError, ConnectRpcService, DeadlinePolicy, Interceptor, Limits, Next, Router,
    interceptor::{UnaryRequest, UnaryResponse},
};
use http::{Request, Response};
use tonic::{body::Body, server::NamedService};
use tower::Service;

use crate::{
    actor::Actor, features::get_release_intent::rpc::ReleaseIntentRpc,
    grpc::auth_layer::scoped_token_permits, queries::get_release_intent::ReleaseIntentQuery,
};

#[derive(Clone)]
pub(crate) struct ReleaseIntentAdapter(ConnectRpcService<Router>);

pub(crate) fn adapter(query: ReleaseIntentQuery) -> ReleaseIntentAdapter {
    let router = Router::new().add_service(Arc::new(ReleaseIntentRpc(query)));
    ReleaseIntentAdapter(
        ConnectRpcService::new(router)
            .with_limits(
                Limits::default()
                    .with_max_request_body_size(8 * 1024 + 5)
                    .with_max_message_size(8 * 1024)
                    .with_element_memory_limit(64 * 1024),
            )
            .with_deadline_policy(
                DeadlinePolicy::new()
                    .with_default_timeout(Duration::from_secs(5))
                    .with_max(Duration::from_secs(10)),
            )
            .with_interceptor(Authorize),
    )
}

impl NamedService for ReleaseIntentAdapter {
    const NAME: &'static str = "forest.v1.ReleaseIntentService";
}

impl Service<Request<Body>> for ReleaseIntentAdapter {
    type Response = Response<Body>;
    type Error = Infallible;
    type Future = Pin<Box<dyn Future<Output = Result<Self::Response, Self::Error>> + Send>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        <ConnectRpcService<Router> as Service<Request<Body>>>::poll_ready(&mut self.0, cx)
    }

    fn call(&mut self, request: Request<Body>) -> Self::Future {
        let future = self.0.call(request);
        Box::pin(async move { future.await.map(|response| response.map(Body::new)) })
    }
}

struct Authorize;

#[connectrpc::async_trait]
impl Interceptor for Authorize {
    async fn intercept_unary(
        &self,
        req: UnaryRequest,
        next: Next<'_>,
    ) -> Result<UnaryResponse, ConnectError> {
        let path = req.ctx.path().unwrap_or_default();
        let actor = req
            .ctx
            .extensions()
            .get::<Actor>()
            .ok_or_else(|| ConnectError::unauthenticated("authentication required"))?;
        if !matches!(
            path,
            "/forest.v1.ReleaseIntentService/GetReleaseIntent"
                | "/forest.v1.ReleaseIntentService/ListReleaseIntents"
                | "/forest.v1.ReleaseIntentService/WatchReleaseIntent"
        ) || matches!(actor, Actor::App { scopes: Some(scopes), .. } if !scoped_token_permits(path, scopes))
        {
            return Err(ConnectError::permission_denied(
                "credential does not allow this release read",
            ));
        }
        next.run(req).await
    }
}
