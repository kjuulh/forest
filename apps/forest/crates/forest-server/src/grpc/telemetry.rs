use std::{
    pin::Pin,
    task::{Context, Poll},
};

use http::HeaderMap;
use http_body::{Body as _, Frame, SizeHint};
use opentelemetry::{
    KeyValue, global,
    metrics::Histogram,
    propagation::{Extractor, TextMapPropagator},
    trace::Status as SpanStatus,
};
use opentelemetry_sdk::propagation::TraceContextPropagator;
use tokio::time::Instant;
use tonic::{Code, Status, body::Body};
use tower::{Layer, Service};
use tracing::Instrument as _;
use tracing_opentelemetry::OpenTelemetrySpanExt as _;

#[derive(Clone)]
pub(super) struct RpcTelemetry(Histogram<f64>);

impl RpcTelemetry {
    pub(super) fn from_env() -> Option<Self> {
        std::env::var("OTEL_SERVICE_NAME").ok()?;
        Some(Self::new(&global::meter("forest-server.grpc")))
    }

    fn new(meter: &opentelemetry::metrics::Meter) -> Self {
        Self(
            meter
                .f64_histogram("rpc.server.call.duration")
                .with_unit("s")
                .with_description("Duration of inbound gRPC calls through their final status")
                .with_boundaries(vec![
                    0.005, 0.01, 0.025, 0.05, 0.075, 0.1, 0.25, 0.5, 0.75, 1., 2.5, 5., 7.5, 10.,
                    15., 20., 25., 30., 35., 40., 45., 50., 60., 90., 120.,
                ])
                .build(),
        )
    }
}

impl<S> Layer<S> for RpcTelemetry {
    type Service = ObserveRpc<S>;

    fn layer(&self, inner: S) -> Self::Service {
        ObserveRpc {
            inner,
            duration: self.0.clone(),
        }
    }
}

#[derive(Clone)]
pub(super) struct ObserveRpc<S> {
    inner: S,
    duration: Histogram<f64>,
}

impl<S> Service<http::Request<Body>> for ObserveRpc<S>
where
    S: Service<http::Request<Body>, Response = http::Response<Body>>,
    S::Future: Send + 'static,
{
    type Response = S::Response;
    type Error = S::Error;
    type Future = futures::future::BoxFuture<'static, Result<Self::Response, Self::Error>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, request: http::Request<Body>) -> Self::Future {
        let start = Instant::now();
        let (method, shape) = rpc_method(request.uri().path());
        let name = if method == "_OTHER" { "grpc" } else { method };
        let span = tracing::info_span!(
            "grpc", otel.name = name, otel.kind = "server",
            rpc.system.name = "grpc", rpc.method = method,
            rpc.status_code = tracing::field::Empty, error.type = tracing::field::Empty,
        );
        if request.headers().contains_key("traceparent") {
            let _ =
                span.set_parent(TraceContextPropagator::new().extract(&Headers(request.headers())));
        }
        let future = span.in_scope(|| self.inner.call(request));
        let call = Call {
            start,
            method,
            shape,
            span: span.clone(),
            duration: self.duration.clone(),
            status: Code::Cancelled,
        };
        Box::pin(
            async move {
                match future.await {
                    Ok(response) => {
                        if let Some(status) = grpc_status(response.headers()) {
                            call.finish(status);
                            return Ok(response);
                        }
                        if response.body().is_end_stream() {
                            call.finish(Code::Unknown);
                            return Ok(response);
                        }
                        Ok(response.map(|inner| {
                            Body::new(ObserveBody {
                                inner,
                                call: Some(call),
                            })
                        }))
                    }
                    Err(error) => {
                        call.finish(Code::Unknown);
                        Err(error)
                    }
                }
            }
            .instrument(span),
        )
    }
}

fn rpc_method(path: &str) -> (&'static str, &'static str) {
    match path {
        "/grpc.health.v1.Health/Check" => ("grpc.health.v1.Health/Check", "unary"),
        "/grpc.health.v1.Health/Watch" => ("grpc.health.v1.Health/Watch", "streaming"),
        path => include!(concat!(env!("OUT_DIR"), "/rpc_methods.rs")),
    }
}

fn grpc_status(headers: &HeaderMap) -> Option<Code> {
    headers
        .get("grpc-status")
        .map(|value| Code::from_bytes(value.as_bytes()))
}

struct Headers<'a>(&'a HeaderMap);

impl Extractor for Headers<'_> {
    fn get(&self, key: &str) -> Option<&str> {
        self.0.get(key)?.to_str().ok()
    }

    fn keys(&self) -> Vec<&str> {
        self.0.keys().map(|name| name.as_str()).collect()
    }
}

struct Call {
    start: Instant,
    method: &'static str,
    shape: &'static str,
    span: tracing::Span,
    duration: Histogram<f64>,
    status: Code,
}

impl Call {
    fn finish(mut self, code: Code) {
        self.status = code;
    }
}

impl Drop for Call {
    fn drop(&mut self) {
        let status = match self.status {
            Code::Ok => "OK",
            Code::Cancelled => "CANCELLED",
            Code::Unknown => "UNKNOWN",
            Code::InvalidArgument => "INVALID_ARGUMENT",
            Code::DeadlineExceeded => "DEADLINE_EXCEEDED",
            Code::NotFound => "NOT_FOUND",
            Code::AlreadyExists => "ALREADY_EXISTS",
            Code::PermissionDenied => "PERMISSION_DENIED",
            Code::ResourceExhausted => "RESOURCE_EXHAUSTED",
            Code::FailedPrecondition => "FAILED_PRECONDITION",
            Code::Aborted => "ABORTED",
            Code::OutOfRange => "OUT_OF_RANGE",
            Code::Unimplemented => "UNIMPLEMENTED",
            Code::Internal => "INTERNAL",
            Code::Unavailable => "UNAVAILABLE",
            Code::DataLoss => "DATA_LOSS",
            Code::Unauthenticated => "UNAUTHENTICATED",
        };
        self.span.record("rpc.status_code", status);
        let elapsed = self.start.elapsed().as_secs_f64();
        let mut extra = None;
        let failed = matches!(
            self.status,
            Code::Unknown
                | Code::DeadlineExceeded
                | Code::Unimplemented
                | Code::Internal
                | Code::Unavailable
                | Code::DataLoss
        );
        if failed {
            self.span.record("error.type", status);
            self.span.set_status(SpanStatus::error(status));
            extra = Some(KeyValue::new("error.type", status));
        }
        // A proxy can time out before Forest has a status to send back.
        if self.status == Code::Cancelled && self.shape == "unary" && elapsed >= 40. {
            extra = Some(KeyValue::new("forest.rpc.late_cancellation", "true"));
        }
        let base = [
            KeyValue::new("rpc.system.name", "grpc"),
            KeyValue::new("rpc.method", self.method),
            KeyValue::new("rpc.status_code", status),
            KeyValue::new("forest.rpc.shape", self.shape),
        ];
        if let Some(extra) = extra {
            let [system, method, status, shape] = base;
            self.duration
                .record(elapsed, &[system, method, status, shape, extra]);
        } else {
            self.duration.record(elapsed, &base);
        }
    }
}

struct ObserveBody {
    inner: Body,
    call: Option<Call>,
}

impl http_body::Body for ObserveBody {
    type Data = bytes::Bytes;
    type Error = Status;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        let this = &mut *self;
        let frame = if let Some(call) = &this.call {
            call.span
                .in_scope(|| Pin::new(&mut this.inner).poll_frame(cx))
        } else {
            Pin::new(&mut this.inner).poll_frame(cx)
        };
        let code = match &frame {
            Poll::Ready(Some(Ok(frame))) => frame
                .trailers_ref()
                .map(|trailers| grpc_status(trailers).unwrap_or(Code::Unknown))
                .or_else(|| this.inner.is_end_stream().then_some(Code::Unknown)),
            Poll::Ready(Some(Err(status))) => Some(status.code()),
            Poll::Ready(None) => Some(Code::Unknown),
            Poll::Pending => None,
        };
        if let Some(code) = code
            && let Some(call) = this.call.take()
        {
            call.finish(code);
        }
        frame
    }

    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.inner.size_hint()
    }
}

#[cfg(test)]
mod tests;
