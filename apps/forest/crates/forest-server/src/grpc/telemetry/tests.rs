use std::{convert::Infallible, sync::Arc, time::Duration};

use axum::{Router, body::Bytes, routing::post};
use futures::{FutureExt, stream};
use http::{HeaderValue, Request, Response};
use http_body_util::{BodyExt as _, StreamBody};
use opentelemetry::{metrics::MeterProvider as _, trace::TracerProvider as _};
use opentelemetry_otlp::{MetricExporter, SpanExporter, WithExportConfig as _};
use opentelemetry_proto::tonic::{
    collector::{metrics::v1::ExportMetricsServiceRequest, trace::v1::ExportTraceServiceRequest},
    common::v1::{KeyValue as OtlpKeyValue, any_value::Value},
    metrics::v1::metric::Data,
    trace::v1::span::SpanKind,
};
use opentelemetry_sdk::{Resource, metrics::SdkMeterProvider, trace::SdkTracerProvider};
use prost::Message as _;
use tokio::{
    net::TcpListener,
    sync::{Notify, mpsc},
};
use tokio_stream::wrappers::TcpListenerStream;
use tonic_health::pb::{
    HealthCheckRequest, HealthCheckResponse,
    health_check_response::ServingStatus,
    health_client::HealthClient,
    health_server::{Health, HealthServer},
};
use tower::{ServiceExt as _, service_fn};
use tracing_subscriber::prelude::*;

use super::*;

const READ: &str = "forest.v1.ReleaseService/GetReleaseIntentStates";
const APPROVE: &str = "forest.v1.ReleaseService/ApprovePlanStage";
const REJECT: &str = "forest.v1.ReleaseService/RejectPlanStage";

#[derive(Clone, Default)]
struct PendingHealth {
    started: Arc<Notify>,
    check_dropped: Arc<Notify>,
    watch_dropped: Arc<Notify>,
}

struct DropNotify(Arc<Notify>);
impl Drop for DropNotify {
    fn drop(&mut self) {
        self.0.notify_one();
    }
}

#[tonic::async_trait]
impl Health for PendingHealth {
    async fn check(
        &self,
        request: tonic::Request<HealthCheckRequest>,
    ) -> Result<tonic::Response<HealthCheckResponse>, Status> {
        if request.get_ref().service == "ready" {
            return Ok(tonic::Response::new(HealthCheckResponse {
                status: ServingStatus::Serving as i32,
            }));
        }
        let _dropped = DropNotify(self.check_dropped.clone());
        self.started.notify_one();
        std::future::pending().await
    }

    type WatchStream = futures::stream::BoxStream<'static, Result<HealthCheckResponse, Status>>;

    async fn watch(
        &self,
        _: tonic::Request<HealthCheckRequest>,
    ) -> Result<tonic::Response<Self::WatchStream>, Status> {
        use futures::StreamExt as _;
        let dropped = DropNotify(self.watch_dropped.clone());
        let stream = stream::iter([Ok(HealthCheckResponse {
            status: ServingStatus::Serving as i32,
        })])
        .chain(stream::pending())
        .map(move |message| {
            let _ = &dropped;
            message
        });
        Ok(tonic::Response::new(stream.boxed()))
    }
}

async fn observe_real_transport(layer: RpcTelemetry) -> anyhow::Result<()> {
    let health = PendingHealth::default();
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = format!("http://{}", listener.local_addr()?);
    let server = tonic::transport::Server::builder()
        .layer(layer)
        .add_service(HealthServer::new(health.clone()))
        .serve_with_incoming(TcpListenerStream::new(listener));
    let task = tokio::spawn(server);
    let channel = tonic::transport::Endpoint::from_shared(endpoint)?
        .connect()
        .await?;
    let mut client = HealthClient::new(channel);
    let ready = HealthCheckRequest {
        service: "ready".into(),
    };
    assert_eq!(
        client.check(ready).await?.into_inner().status(),
        ServingStatus::Serving
    );

    let wait = Duration::from_secs(2);
    let mut timeout = tonic::Request::new(HealthCheckRequest::default());
    timeout.set_timeout(Duration::from_millis(100));
    let status = client.check(timeout).await.unwrap_err();
    assert_eq!(status.code(), Code::Cancelled);
    tokio::time::timeout(wait, health.started.notified()).await?;
    tokio::time::timeout(wait, health.check_dropped.notified()).await?;

    let mut disconnected = client.clone();
    let call = tokio::spawn(async move { disconnected.check(HealthCheckRequest::default()).await });
    tokio::time::timeout(wait, health.started.notified()).await?;
    call.abort();
    assert!(call.await.unwrap_err().is_cancelled());
    tokio::time::timeout(wait, health.check_dropped.notified()).await?;

    let mut watch = client
        .watch(HealthCheckRequest::default())
        .await?
        .into_inner();
    assert_eq!(
        watch.message().await?.unwrap().status(),
        ServingStatus::Serving
    );
    drop(watch);
    tokio::time::timeout(wait, health.watch_dropped.notified()).await?;
    task.abort();
    Ok(())
}

fn string_attr<'a>(attrs: &'a [OtlpKeyValue], key: &str) -> &'a str {
    attrs
        .iter()
        .find_map(|attr| match &attr.value.as_ref()?.value {
            Some(Value::StringValue(value)) if attr.key == key => Some(value.as_str()),
            _ => None,
        })
        .unwrap_or("")
}

#[tokio::test]
async fn exports_one_terminal_observation_per_call_without_unbounded_method_labels()
-> anyhow::Result<()> {
    let (metrics_tx, mut metrics_rx) = mpsc::unbounded_channel();
    let (traces_tx, mut traces_rx) = mpsc::unbounded_channel();
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = format!("http://{}", listener.local_addr()?);
    let router = Router::new()
        .route(
            "/v1/metrics",
            post(move |body: Bytes| async move {
                metrics_tx
                    .send(ExportMetricsServiceRequest::decode(body).unwrap())
                    .unwrap();
            }),
        )
        .route(
            "/v1/traces",
            post(move |body: Bytes| async move {
                traces_tx
                    .send(ExportTraceServiceRequest::decode(body).unwrap())
                    .unwrap();
            }),
        );
    let receiver = tokio::spawn(async move { axum::serve(listener, router).await });
    let resource = Resource::builder_empty()
        .with_service_name("forest")
        .with_attribute(KeyValue::new("deployment.environment.name", "development"))
        .build();
    let metrics = SdkMeterProvider::builder()
        .with_resource(resource.clone())
        .with_periodic_exporter(
            MetricExporter::builder()
                .with_http()
                .with_endpoint(format!("{endpoint}/v1/metrics"))
                .build()?,
        )
        .build();
    let traces = SdkTracerProvider::builder()
        .with_resource(resource)
        .with_batch_exporter(
            SpanExporter::builder()
                .with_http()
                .with_endpoint(format!("{endpoint}/v1/traces"))
                .build()?,
        )
        .build();
    let _subscriber = tracing::subscriber::set_default(
        tracing_subscriber::registry().with(
            tracing_opentelemetry::layer()
                .with_tracer(traces.tracer("rpc-test"))
                .with_filter(tracing_subscriber::filter::filter_fn(|m| {
                    m.is_span() && m.name() == "grpc"
                })),
        ),
    );
    let layer = RpcTelemetry::new(&metrics.meter("rpc-test"));
    let service = layer.layer(service_fn(|request: Request<Body>| async move {
        if request.headers().contains_key("test-pending") {
            return std::future::pending().await;
        }
        let response = match request.uri().path().strip_prefix('/').unwrap() {
            READ | APPROVE => {
                let code = if request.uri().path().ends_with("GetReleaseIntentStates") {
                    "0"
                } else {
                    "4"
                };
                let mut trailers = HeaderMap::new();
                trailers.insert("grpc-status", HeaderValue::from_static(code));
                Response::new(Body::new(StreamBody::new(stream::iter([
                    Ok::<_, Status>(Frame::data(Bytes::from_static(b"response"))),
                    Ok(Frame::trailers(trailers)),
                ]))))
            }
            REJECT => Response::builder()
                .header("grpc-status", "14")
                .body(Body::empty())
                .unwrap(),
            _ => Response::builder()
                .header("grpc-status", "12")
                .body(Body::empty())
                .unwrap(),
        };
        Ok::<_, Infallible>(response)
    }));

    for method in [
        READ,
        APPROVE,
        REJECT,
        "forest.v1.ReleaseService/unrecognised-user-input",
    ] {
        let request = Request::post(format!("/{method}"))
            .header(
                "traceparent",
                "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01",
            )
            .body(Body::empty())?;
        service
            .clone()
            .oneshot(request)
            .await?
            .into_body()
            .collect()
            .await?;
    }
    observe_real_transport(layer).await?;
    tokio::time::pause();
    for delay_ms in [39_999, 40_000] {
        let request = Request::post(format!("/{READ}"))
            .header("test-pending", "true")
            .body(Body::empty())?;
        let mut pending = Box::pin(service.clone().oneshot(request));
        assert!(pending.as_mut().now_or_never().is_none());
        tokio::time::advance(Duration::from_millis(delay_ms)).await;
        drop(pending);
    }
    tokio::time::resume();

    tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
        metrics.shutdown()?;
        traces.shutdown()?;
        Ok(())
    })
    .await??;
    receiver.abort();
    let metrics = tokio::time::timeout(Duration::from_secs(2), metrics_rx.recv())
        .await?
        .unwrap();
    let traces = tokio::time::timeout(Duration::from_secs(2), traces_rx.recv())
        .await?
        .unwrap();
    let resource = &metrics.resource_metrics[0];
    let attrs = &resource.resource.as_ref().unwrap().attributes;
    assert_eq!(string_attr(attrs, "service.name"), "forest");
    assert_eq!(
        string_attr(attrs, "deployment.environment.name"),
        "development"
    );
    let duration = &resource.scope_metrics[0].metrics[0];
    assert_eq!(duration.name, "rpc.server.call.duration");
    assert_eq!(duration.unit, "s");
    let Some(Data::Histogram(histogram)) = &duration.data else {
        panic!("expected a histogram")
    };
    let mut actual = histogram
        .data_points
        .iter()
        .map(|point| {
            assert!(
                point
                    .explicit_bounds
                    .windows(2)
                    .all(|pair| pair[0] < pair[1])
            );
            for bound in [20., 40., 60.] {
                assert!(point.explicit_bounds.contains(&bound));
            }
            (
                string_attr(&point.attributes, "rpc.method"),
                string_attr(&point.attributes, "rpc.status_code"),
                string_attr(&point.attributes, "forest.rpc.shape"),
                string_attr(&point.attributes, "forest.rpc.late_cancellation"),
                point.count,
            )
        })
        .collect::<Vec<_>>();
    let mut expected = [
        (READ, "OK", "unary", "", 1),
        (READ, "CANCELLED", "unary", "", 1),
        (READ, "CANCELLED", "unary", "true", 1),
        (APPROVE, "DEADLINE_EXCEEDED", "unary", "", 1),
        (REJECT, "UNAVAILABLE", "unary", "", 1),
        ("_OTHER", "UNIMPLEMENTED", "unknown", "", 1),
        (
            "grpc.health.v1.Health/Watch",
            "CANCELLED",
            "streaming",
            "",
            1,
        ),
        ("grpc.health.v1.Health/Check", "CANCELLED", "unary", "", 2),
        ("grpc.health.v1.Health/Check", "OK", "unary", "", 1),
    ];
    actual.sort_unstable();
    expected.sort_unstable();
    assert_eq!(actual, expected);

    let spans = &traces.resource_spans[0].scope_spans[0].spans;
    assert_eq!(
        spans.len(),
        expected
            .iter()
            .map(|record| record.4 as usize)
            .sum::<usize>()
    );
    let span = spans.iter().find(|span| span.name == APPROVE).unwrap();
    assert_eq!(span.kind, SpanKind::Server as i32);
    assert_eq!(
        string_attr(&span.attributes, "rpc.status_code"),
        "DEADLINE_EXCEEDED"
    );
    assert_eq!(
        string_attr(&span.attributes, "error.type"),
        "DEADLINE_EXCEEDED"
    );
    assert_eq!(hex::encode(&span.parent_span_id), "00f067aa0ba902b7");
    Ok(())
}
