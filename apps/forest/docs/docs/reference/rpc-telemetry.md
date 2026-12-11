# RPC telemetry

Forest exports gRPC server spans and a histogram, `rpc.server.call.duration`, in seconds. One observation covers the call from arrival through its final gRPC status, including a streaming response's trailers. A response abandoned before a status is visible records `CANCELLED`. The ALB or client can see a different status than the server; for example, a proxy timeout can appear as `UNAVAILABLE` to the client and a cancellation at the server.

| Field | Values |
|---|---|
| `rpc.system.name` | `grpc` |
| `rpc.method` | Fully qualified method, e.g. `forest.v1.ReleaseService/GetReleaseIntentStates`; `_OTHER` for unrecognised paths |
| `rpc.status_code` | Uppercase gRPC status, e.g. `OK`, `DEADLINE_EXCEEDED`, `UNAVAILABLE`, `CANCELLED`; missing terminal status on a completed response is `UNKNOWN` |
| `error.type` | Status for `UNKNOWN`, `DEADLINE_EXCEEDED`, `UNIMPLEMENTED`, `INTERNAL`, `UNAVAILABLE` or `DATA_LOSS`; otherwise absent |
| `forest.rpc.shape` | Histogram only: `unary`, `streaming` or `unknown`. A deliberately long-lived stream is not a slow unary call. |
| `forest.rpc.late_cancellation` | Histogram only: `true` when a unary call is cancelled after at least 40 seconds; otherwise absent. It does not identify who ended the call. |

Spans use kind `SERVER` and the fully qualified method as the name (`grpc` for `_OTHER`). The histogram has explicit buckets up to 120 seconds, including 20, 40 and 60 seconds. Neither signal includes request payloads, user identifiers, status messages or unrecognised paths.

`OTEL_SERVICE_NAME` activates OTLP export; without it Forest keeps its stdout-only configuration. On hosted ECS the existing task definition supplies `OTEL_SERVICE_NAME=forest`, `OTEL_EXPORTER_OTLP_ENDPOINT` and the OTLP authentication headers. Its account-local collector sets `deployment.environment.name` to `development` or `production` and forwards to Dash0. For a self-hosted collector the equivalent resource attribute can be supplied in `OTEL_RESOURCE_ATTRIBUTES`.

The RPC spans are at INFO level. Self-hosted deployments using a restrictive `RUST_LOG` need `forest_server::grpc::telemetry=info` in the filter to export them. Metrics are independent of log filtering.
