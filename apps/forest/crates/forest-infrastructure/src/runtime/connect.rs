use std::{
    convert::Infallible,
    future::Future,
    marker::PhantomData,
    pin::Pin,
    task::{Context, Poll},
    time::Duration,
};

use connectrpc::{ConnectRpcService, DeadlinePolicy, Interceptor, Limits, Router};
use http::{Request, Response};
use tonic::{body::Body, server::NamedService};
use tower::Service;

pub trait ConnectService {
    const NAME: &'static str;
}

pub struct ConnectAdapter<S> {
    service: ConnectRpcService<Router>,
    name: PhantomData<fn() -> S>,
}

impl<S> ConnectAdapter<S> {
    pub fn new(router: Router, interceptor: impl Interceptor + 'static) -> Self {
        Self {
            service: ConnectRpcService::new(router)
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
                .with_interceptor(interceptor),
            name: PhantomData,
        }
    }
}

impl<S> Clone for ConnectAdapter<S> {
    fn clone(&self) -> Self {
        Self {
            service: self.service.clone(),
            name: PhantomData,
        }
    }
}

impl<S: ConnectService> NamedService for ConnectAdapter<S> {
    const NAME: &'static str = S::NAME;
}

impl<S> Service<Request<Body>> for ConnectAdapter<S> {
    type Response = Response<Body>;
    type Error = Infallible;
    type Future = Pin<Box<dyn Future<Output = Result<Self::Response, Self::Error>> + Send>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        <ConnectRpcService<Router> as Service<Request<Body>>>::poll_ready(&mut self.service, cx)
    }

    fn call(&mut self, request: Request<Body>) -> Self::Future {
        let future = self.service.call(request);
        Box::pin(async move { future.await.map(|response| response.map(Body::new)) })
    }
}
