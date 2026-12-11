use std::{
    collections::HashMap,
    convert::Infallible,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
    time::Duration,
};

use http::HeaderMap;
use http_body::{Body as _, Frame, SizeHint};
use opentelemetry::{
    KeyValue,
    metrics::{Counter, Histogram, Meter, MeterProvider as _},
    propagation::{Extractor, TextMapPropagator},
    trace::Status as SpanStatus,
};
use opentelemetry_sdk::{metrics::SdkMeterProvider, propagation::TraceContextPropagator};
use tokio::time::Instant;
use tonic::{Code, Status, body::Body, server::NamedService, service::RoutesBuilder};
use tower::{Layer, Service};
use tracing::Instrument as _;
use tracing_opentelemetry::OpenTelemetrySpanExt as _;

const HEALTH_SERVICE: &str = "grpc.health.v1.Health";
type Method = (&'static str, &'static str);

pub(super) struct Routes {
    routes: RoutesBuilder,
    telemetry: Option<(SdkMeterProvider, RpcTelemetry)>,
}

impl Routes {
    pub(super) fn new(meter: Option<&SdkMeterProvider>) -> Self {
        Self {
            routes: tonic::service::Routes::builder(),
            telemetry: meter.map(|meter| {
                (
                    meter.clone(),
                    RpcTelemetry::new(&meter.meter("forest-server.grpc")),
                )
            }),
        }
    }

    pub(super) fn add_service<S>(mut self, service: S) -> Self
    where
        S: Service<http::Request<Body>, Response = http::Response<Body>, Error = Infallible>
            + NamedService
            + Clone
            + Send
            + Sync
            + 'static,
        S::Future: Send + 'static,
    {
        if let Some((_, telemetry)) = &mut self.telemetry {
            telemetry.register(S::NAME);
        }
        self.routes.add_service(service);
        self
    }

    pub(super) async fn finish(self) -> (tonic::service::Routes, Option<RpcTelemetry>) {
        let telemetry = if let Some((meter, telemetry)) = self.telemetry {
            // The first collected sample must be zero, but collector failure may not prevent serving.
            let flush = tokio::task::spawn_blocking(move || meter.force_flush());
            match tokio::time::timeout(Duration::from_millis(500), flush).await {
                Ok(Ok(Ok(()))) => {}
                _ => tracing::warn!(
                    "initial RPC counter export not confirmed; serving without a zero baseline"
                ),
            }
            Some(telemetry)
        } else {
            None
        };
        (self.routes.routes(), telemetry)
    }
}

#[derive(Clone)]
pub(super) struct RpcTelemetry {
    duration: Histogram<f64>,
    calls: Counter<u64>,
    methods: Arc<HashMap<&'static str, Method>>,
}

impl RpcTelemetry {
    fn new(meter: &Meter) -> Self {
        Self {
            duration: meter
                .f64_histogram("rpc.server.call.duration")
                .with_unit("s")
                .with_description("Duration of inbound gRPC calls through their final status")
                .with_boundaries(vec![
                    0.005, 0.01, 0.025, 0.05, 0.075, 0.1, 0.25, 0.5, 0.75, 1., 2.5, 5., 7.5, 10.,
                    15., 20., 25., 30., 35., 40., 45., 50., 60., 90., 120.,
                ])
                .build(),
            calls: meter
                .u64_counter("forest.rpc.server.calls")
                .with_description("Completed Forest RPC calls grouped by alert outcome")
                .with_unit("{call}")
                .build(),
            methods: Arc::default(),
        }
    }

    fn register(&mut self, service: &str) {
        let methods = Arc::make_mut(&mut self.methods);
        for &(name, shape) in service_methods(service) {
            methods.insert(name, (name, shape));
            if service != HEALTH_SERVICE && shape == "unary" {
                for outcome in AlertOutcome::ALL {
                    record_calls(&self.calls, name, shape, outcome, 0);
                }
            }
        }
    }
}

impl<S> Layer<S> for RpcTelemetry {
    type Service = ObserveRpc<S>;

    fn layer(&self, inner: S) -> Self::Service {
        ObserveRpc {
            inner,
            telemetry: self.clone(),
        }
    }
}

#[derive(Clone)]
pub(super) struct ObserveRpc<S> {
    inner: S,
    telemetry: RpcTelemetry,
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
        let (method, shape) = request
            .uri()
            .path()
            .strip_prefix('/')
            .and_then(|path| self.telemetry.methods.get(path))
            .copied()
            .unwrap_or(("_OTHER", "unknown"));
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
            duration: self.telemetry.duration.clone(),
            calls: self.telemetry.calls.clone(),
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

fn service_methods(service: &str) -> &'static [Method] {
    if service == HEALTH_SERVICE {
        &[
            ("grpc.health.v1.Health/Check", "unary"),
            ("grpc.health.v1.Health/Watch", "streaming"),
        ]
    } else {
        include!(concat!(env!("OUT_DIR"), "/rpc_methods.rs"))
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
    calls: Counter<u64>,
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
        let elapsed = self.start.elapsed().as_secs_f64();
        let outcome = match self.status {
            Code::Unavailable => AlertOutcome::Unavailable,
            Code::DeadlineExceeded => AlertOutcome::DeadlineExceeded,
            Code::Internal => AlertOutcome::Internal,
            Code::Cancelled if self.shape == "unary" && elapsed >= 40. => {
                AlertOutcome::LateCancellation
            }
            _ => AlertOutcome::Other,
        };
        if self.method != "_OTHER" && !self.method.starts_with("grpc.health.v1.Health/") {
            record_calls(&self.calls, self.method, self.shape, outcome, 1);
        }
        self.span.record("rpc.status_code", status);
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
        if outcome == AlertOutcome::LateCancellation {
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum AlertOutcome {
    Other,
    Unavailable,
    DeadlineExceeded,
    Internal,
    LateCancellation,
}

impl AlertOutcome {
    const ALL: [Self; 5] = [
        Self::Other,
        Self::Unavailable,
        Self::DeadlineExceeded,
        Self::Internal,
        Self::LateCancellation,
    ];
}

fn record_calls(
    counter: &Counter<u64>,
    method: &'static str,
    shape: &'static str,
    outcome: AlertOutcome,
    count: u64,
) {
    let method = KeyValue::new("rpc.method", method);
    let shape = KeyValue::new("forest.rpc.shape", shape);
    let status = match outcome {
        AlertOutcome::Other => {
            counter.add(count, &[method, shape]);
            return;
        }
        AlertOutcome::Unavailable => "UNAVAILABLE",
        AlertOutcome::DeadlineExceeded => "DEADLINE_EXCEEDED",
        AlertOutcome::Internal => "INTERNAL",
        AlertOutcome::LateCancellation => {
            counter.add(
                count,
                &[
                    method,
                    shape,
                    KeyValue::new("rpc.status_code", "CANCELLED"),
                    KeyValue::new("forest.rpc.late_cancellation", "true"),
                ],
            );
            return;
        }
    };
    counter.add(
        count,
        &[method, shape, KeyValue::new("rpc.status_code", status)],
    );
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
