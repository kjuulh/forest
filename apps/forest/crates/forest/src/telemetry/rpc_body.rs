//! The response body of a gRPC call, holding the call's span open until the
//! stream ends and reading `grpc-status` from the trailers.

use std::{
    pin::Pin,
    task::{Context, Poll},
};

use http::HeaderMap;
use http_body::{Body, Frame, SizeHint};
use tracing::Span;

pub struct RpcBody<B> {
    inner: B,
    span: Span,
}

impl<B> RpcBody<B> {
    pub(super) fn new(inner: B, span: Span) -> Self {
        Self { inner, span }
    }
}

impl<B: Body + Unpin> Body for RpcBody<B> {
    type Data = B::Data;
    type Error = B::Error;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        let this = self.get_mut();
        let polled = Pin::new(&mut this.inner).poll_frame(cx);
        match &polled {
            Poll::Ready(Some(Ok(frame))) => {
                if let Some(trailers) = frame.trailers_ref() {
                    record_status(&this.span, trailers);
                }
            }
            Poll::Ready(Some(Err(_))) => {
                this.span.record("error.type", "stream");
                this.span.record("otel.status_code", "ERROR");
            }
            _ => {}
        }
        polled
    }

    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.inner.size_hint()
    }
}

/// Records `grpc-status` when `headers` carry one (a trailers-only error
/// reply, or the trailers of any reply).
pub(super) fn record_status(span: &Span, headers: &HeaderMap) {
    let Some(code) = grpc_status(headers) else {
        return;
    };
    span.record("rpc.grpc.status_code", code);
    if code != 0 {
        span.record("error.type", format!("{:?}", tonic::Code::from_i32(code)));
        span.record("otel.status_code", "ERROR");
    }
}

pub(super) fn grpc_status(headers: &HeaderMap) -> Option<i32> {
    headers.get("grpc-status")?.to_str().ok()?.parse().ok()
}
