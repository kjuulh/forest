//! One CLIENT span per gRPC call. The span lives as long as the response
//! body, so streaming calls (downloads, uploads, release waits) are timed
//! until the stream ends, not only until the headers arrive.

use std::{
    future::Future,
    pin::Pin,
    task::{Context, Poll},
};

use tower::Service;
use tracing::{Instrument, Span, field::Empty};

use super::rpc_body::{RpcBody, record_status};

type BoxFuture<T> = Pin<Box<dyn Future<Output = T> + Send + 'static>>;

/// Wraps a gRPC transport so each call gets a span.
#[derive(Clone)]
pub struct RpcSpan<S> {
    inner: S,
}

impl<S> RpcSpan<S> {
    pub fn new(inner: S) -> Self {
        Self { inner }
    }
}

impl<S, ReqBody, ResBody> Service<http::Request<ReqBody>> for RpcSpan<S>
where
    S: Service<http::Request<ReqBody>, Response = http::Response<ResBody>>,
    S::Future: Send + 'static,
    ResBody: Send + 'static,
{
    type Response = http::Response<RpcBody<ResBody>>;
    type Error = S::Error;
    type Future = BoxFuture<Result<Self::Response, S::Error>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, req: http::Request<ReqBody>) -> Self::Future {
        let span = rpc_span(req.uri().path());
        let call = self.inner.call(req).instrument(span.clone());
        Box::pin(async move {
            match call.await {
                Ok(response) => {
                    record_status(&span, response.headers());
                    Ok(response.map(|body| RpcBody::new(body, span)))
                }
                Err(err) => {
                    span.record("error.type", "transport");
                    span.record("otel.status_code", "ERROR");
                    Err(err)
                }
            }
        })
    }
}

/// `path` is `/<package.Service>/<Method>`; the names come from the proto,
/// never from user input.
fn rpc_span(path: &str) -> Span {
    let (service, method) = split_path(path);
    tracing::info_span!(
        target: super::TARGET,
        "rpc",
        otel.name = format!("{service}/{method}"),
        otel.kind = "client",
        otel.status_code = Empty,
        rpc.system = "grpc",
        rpc.service = service,
        rpc.method = method,
        rpc.grpc.status_code = Empty,
        error.type = Empty,
    )
}

pub(super) fn split_path(path: &str) -> (&str, &str) {
    let path = path.trim_start_matches('/');
    path.split_once('/').unwrap_or((path, "unknown"))
}
