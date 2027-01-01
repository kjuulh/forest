# Telemetry Reference

After v0.3.15 (detect: `forest --version` newer than 0.3.15). The forest CLI can send one OpenTelemetry trace for each command you run. **It is off unless you set an OTLP endpoint**. With no `OTEL_*` variables set, forest opens no connection, starts no thread and prints nothing extra. Telemetry goes through [nospan](https://github.com/kjuulh/nospan).

## Turning it on

| Variable | Effect |
|---|---|
| `OTEL_EXPORTER_OTLP_ENDPOINT` | Turns export on: OTLP/HTTP protobuf to `<endpoint>/v1/traces` (and `/v1/logs`) |
| `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT` | Turns trace export on, with this exact URL |
| `OTEL_SERVICE_NAME`, `OTEL_RESOURCE_ATTRIBUTES` | Resource overrides. The default service name is `forest` |
| `OTEL_EXPORTER_OTLP_HEADERS` | Headers for the collector, such as an API key. Never recorded |
| `OTEL_EXPORTER_OTLP_TIMEOUT` | How long forest waits at exit to deliver, in ms (default 2000) |
| `TRACEPARENT`, `TRACESTATE` | Joins the trace of the process that started forest. Doesn't turn export on by itself |
| `OTEL_SDK_DISABLED=true`, `OTEL_TRACES_EXPORTER=none` | Off |
| `NOSPAN_CAPTURE=off` | Records only the executable name and exit code. It can lower what forest records, never raise it |

```bash
export OTEL_EXPORTER_OTLP_ENDPOINT=http://localhost:4318
forest run build
```

If the collector can't be reached, the command still runs and exits with its normal code and output. Spans that can't be delivered are dropped.

## What is recorded

By default only the names of things, never their values.

| Span | When | Attributes |
|---|---|---|
| `forest <command path>`, for example `forest release prepare` | Every command; the root span, or a child of an incoming `TRACEPARENT` | `nospan.cli.command`; `nospan.cli.flags`, the names of the flags set on the command line; `process.exit.code`; `error.type` (`exit_<n>`); `process.executable.name`/`.path`, `process.pid`, `process.parent_pid`, `process.args_count`, `process.interactive`. On failure the status message is the error, scrubbed |
| `command` | The command's work under the root span | none |
| `<service>/<method>`, for example `forest.v1.ReleaseService/WaitRelease` | Every authenticated call to the Forest server. Streaming calls (downloads, uploads, release waits) last until the stream ends | `rpc.system`, `rpc.service`, `rpc.method`, `rpc.grpc.status_code`, `error.type` (the gRPC code, or `transport`/`stream`) |
| `cue`, `bash`, `component`, `deno` | Each `cue` evaluation, inline `forest run` script, binary component and Deno component call | `process.executable.name` (that fixed label, never a path), `process.exit.code`, `error.type` (`exit_<n>`, `signal_<n>`) |

Only these flag values are recorded, as `nospan.cli.flag.<name>`, because they are low-cardinality and never secret: `--format`, `--environment` and `--download-concurrency`.

**Never recorded:** other flag values, positional arguments (command names, component names, paths), the full command line, environment values, stdout and stderr, request and response contents, tokens.

Error messages and forest's warnings and errors (exported as log records) are scrubbed first: URL credentials, tokens, JWTs, key material and `NAME=secret` assignments become `REDACTED`.

## Child processes

Every process forest starts gets `TRACEPARENT` for the span that started it: components, inline scripts, `cue`, `git`. A tool that reads `TRACEPARENT`, such as another forest or a component built with nospan, shows up as a child in the same trace. The other `OTEL_*` variables are inherited as usual. With telemetry off, forest passes on whatever `TRACEPARENT` it received, unchanged.

Tools that `forest global` runs in place of itself join as children: the shim ends forest's span (marked `nospan.cli.exec` with the tool's name) before it `exec`s them. Not joined: the background cache warmers that global tools start, which outlive the command.
