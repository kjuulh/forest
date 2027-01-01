---
type: Decision
title: The forest CLI traces each command through nospan, off unless an OTLP endpoint is set
description: Each forest CLI invocation is one nospan span (command path and flag names only) with INFO tracing spans for gRPC calls and child processes under it; every child process gets TRACEPARENT; DEBUG/TRACE spans and all values stay local.
resource: https://github.com/understory-io/forest/blob/main/apps/forest/crates/forest/src/telemetry/mod.rs
tags: [telemetry, opentelemetry, cli, privacy]
status: stable
generated: { by: claude-code/claude-opus-5-5, at: 2027-01-01T18:00:00Z }
---

**The forest CLI sends one OpenTelemetry trace per command when, and only when, `OTEL_EXPORTER_OTLP_ENDPOINT` (or the traces endpoint) is set. It uses nospan, the operator's OpenTelemetry library for CLIs, pinned to a `rust/v*` git tag because nospan isn't on crates.io.** User-facing reference: `apps/forest/docs/docs/reference/telemetry.md`.

## Decisions

- **Root span from nospan.** `main` calls `nospan::init` before the tokio runtime exists, parses with `tel.parse()` (same clap output and exit codes), and ends with `tel.finish(code)`. Errors go through `tel.fail`, which scrubs them.
- **Child spans are ordinary `tracing` spans** through `tel.layer()`, not a second API. The layer has its own filter: only INFO+ spans and WARN+ events whose target starts with `forest`. The existing `#[instrument]` spans are DEBUG/TRACE and record arguments (paths, config keys and values), so they never leave the process. New INFO spans must carry only fixed, low-cardinality fields.
- **gRPC:** `telemetry::RpcSpan` wraps the transport inside `AuthMiddleware`, so every authenticated call gets a CLIENT span named `<service>/<method>` from the proto path. The span is held by the response body, so streaming calls are timed to the end of the stream, and `grpc-status` is read from headers or trailers. Login and token refresh use their own channel and aren't spanned.
- **Processes:** `telemetry::tokio_command`/`std_command` replace `Command::new` and call `nospan::propagate`. `cue`, inline scripts, binary and Deno components also get a CLIENT span labelled with a fixed name, never a path. The global tool shim hands over through `nospan::exec`, so the tool it replaces itself with joins the trace. Background warmers are left alone because they outlive the invocation. Deep `std::process::exit` calls use `nospan::exit`, so the span is still sent.
- **Flag values:** only `--format`, `--environment` and `--download-concurrency` are allowlisted. Positional arguments, including `forest run` command names, are never recorded.

## nospan pin and TLS

Pinned to `rust/v0.2.0` with `default-features = false` and `tls-no-provider`. `main` installs ring as the process's rustls provider before `init`, so forest still links only ring, not aws-lc. The `rust/v0.1.0` stopgaps are gone: v0.2.0 parents root spans created on tokio workers, and adds `nospan::exit` and `nospan::exec`.

## Landing and release (operator decision, 2027-01-01)

- **Lands as a normal rz review once `kjuulh/forest` is write-through**, not by pushing to Gitea directly. While the project was mirrored, rz refused reviews, and the operator chose write-through over a direct Gitea push.
- **Released as 0.3.22.** The upstream understory-io merge brings in tags 0.3.16–0.3.21. Release tags are immutable, so the fork's next release must be numbered above all of them, not just above the fork's own last release (0.3.15).
