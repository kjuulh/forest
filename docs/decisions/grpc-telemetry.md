---
type: Decision
title: Forest measures gRPC calls through their final status
description: One middleware records duration and outcome on completion or cancellation and exports them through the existing account-local OpenTelemetry sidecar.
resource: https://github.com/understory-io/forest/blob/main/apps/forest/crates/forest-server/src/grpc/telemetry.rs
tags: [observability, grpc]
status: draft
generated: { by: claude-code/openai-codex-gpt-6.2-sol, at: 2026-12-11T08:28:35Z }
sources:
  - id: otel-grpc
    title: OpenTelemetry gRPC semantic conventions
    resource: https://opentelemetry.io/docs/specs/semconv/rpc/grpc/
---

The release history read crossed the shared ALB's apparent idle deadline. The prior middleware only saw HTTP response headers. For gRPC, HTTP 200 can precede a failure in trailers, and a disconnected caller can leave no trailers at all.

Record one server duration and outcome through the status or observed cancellation, using the gRPC OpenTelemetry convention[^otel-grpc]. Use descriptors for the mounted tonic services rather than raw request paths to bound method cardinality. Separate streaming from unary calls so long-lived subscriptions do not skew unary alert latency. Use the existing Canopy SDK and platform ECS sidecar so environment identity and credentials stay with the deployment; no new collector or secret is needed. Forage already exports to Dash0 in both environments and does not change.

Dash0's development preview saw a new cumulative duration series start at 8 and then reach 12; five-minute `increase()` counted 4. Seed the alert counter's four error outcomes plus its non-error outcome at zero for each served unary method instead of recording fake duration samples. Before opening the gRPC listener, allow one initial export attempt with a 500 ms startup budget. A missing or slow collector does not prevent serving; in that case the first-burst guarantee does not hold. The standard duration histogram stays unchanged.

There is no change to the wire contract, timeouts, authentication or release query. Server telemetry cannot attribute the cause of an early disconnect or report an ALB failure that never reached Forest. Verification of hosted ingestion requires the normal dev deployment.

[^otel-grpc]: OpenTelemetry gRPC semantic conventions, server spans and metrics.
