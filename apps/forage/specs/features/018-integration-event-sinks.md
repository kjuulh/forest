# 018 - Integration event sinks

**Status**: in progress on `feat/integration-events`; not deployed.
**Depends on**: 006 (Notification Integrations), 019 (Organisation secrets). Forest emits `forest.integration_event.v1` events (see forest-server).

## Problem

Forest records what it deployed, but nothing outside Forest hears about it
reliably: the notification stream is lossy and reports plan and no-op runs as
successes. Teams want deploy markers in third-party tools (Dash0 first)
without each service wiring vendor credentials into its own Terraform.

**An org admin connects an operator-provided sink, writes a small Rhai script
that turns a Forest integration event into the sink's payload, previews it
against a real event, and Forage delivers every matching event at least once,
with retries and visible delivery status.** A failing sink never affects a
deploy or another sink.

## Behaviour

### 1. Operator sinks (`FORAGE_EVENT_SINKS`)
- R1.1 A JSON list of `{name, kind, endpoint, headers, auth?, organisations}`.
  Only `kind = "otlp_logs"` exists in phase 1.
- R1.2 The endpoint must be HTTPS (`http://localhost` / `127.0.0.1` allowed for development).
- R1.3 A sink is offered to, and usable by, only the organisations it lists.
- R1.4 `auth` is `{scheme: "bearer" | "plain", header?}`. `bearer` sends
  `<header>: Bearer <credential>` (header defaults to `Authorization`); `plain` sends
  `<header>: <credential>` and requires `header`. Header names must be valid HTTP tokens.
  Operator config names no credential: each integration brings its own (R3.5).
- R1.5 An invalid sink list fails startup loudly rather than silently dropping sinks.
- R1.6 Without `FORAGE_EVENT_SINKS`, ingestion and delivery do not start and the
  "Event sink" install option is hidden.

### 2. Credentials
- R2.1 An integration names one of its organisation's own secrets (019), never a value.
- R2.2 At send time Forage resolves it with `ResolveSecret` as Forest's service account,
  for the integration's own organisation only, with purpose
  `integration:<id>/delivery:<id>` (`integration:<id>/test-delivery:<id>` for a test).
  Values are not cached: every send is one audited resolve in Forest.
- R2.3 Resolved values redact in `Debug`/`Display`, are never logged, stored in a
  delivery row, shown in the UI, or passed to a script.
- R2.4 `ResolveSecret` NotFound, PermissionDenied, Unauthenticated, FailedPrecondition and
  InvalidArgument fail the delivery (a retry cannot fix them); any other error retries like a
  network error. Every forest call has a 10 s deadline.

### 3. Event sink definitions (owned by Forest since the move to Forest)

Definitions live in Forest (`EventSinkService`, decision `docs/decisions/event-sinks-in-forest.md`);
Forage reads and writes them through Forest with the acting user's token and keeps delivery,
preview, send-test and the delivery log.

- R3.0a On start, before ingesting, Forage imports every `event_sink` row of its `integrations`
  table into Forest with `ImportEventSink`, keeping the row's id, and marks the row
  (`moved_to_forest_at`). Marked rows are never read again and stay until a later cleanup. A row
  Forest refuses for good is logged; Forest being unavailable retries the pass every 30 s and
  holds ingestion back meanwhile.
- R3.0b Forest validates names, filters, the mapping and the credential. Forage checks only what
  it alone knows: that the sink kind is offered to the organisation and, when the kind sends a
  credential, that one is chosen.
- R3.0c A sink's name is its identity and cannot be changed; the edit form submits the revision
  it showed, and a save over a newer one is refused inline.
- R3.0d Delivery rows are keyed by the sink's Forest id; they no longer reference the
  `integrations` table.

The original requirements below still describe the definition's fields.
- R3.1 Type `event_sink`, config `{sink, mapping, filters: {projects, environments, event_types}, credential?}`.
- R3.2 Empty filter lists match everything; `event_types` entries ending in `.*` match by prefix.
- R3.3 Saving compiles the mapping; a script over 16 KiB or with a syntax error is rejected with the error shown in the form.
- R3.4 Create/edit/delete is admin-only, like other integrations.
- R3.5 When the chosen sink has `auth`, a credential is required and must name an existing
  secret of the organisation; the form offers the organisation's secrets in a "Credential"
  select and links to the Secrets page. Without `auth`, the credential is ignored.

### 4. Mapping (Rhai)
- R4.1 The script sees `event` (the v1 JSON as a map) and returns a map or array (payload),
  `()` (skip) or throws (mapping error).
- R4.2 Limits: 100k operations, bounded expression depth and string/array/map sizes,
  a 50 ms wall-clock deadline, no modules/imports. `print`/`debug` are captured for preview only.
- R4.3 `otlp_logs` wraps returned records (`event_name, time, severity, body, resource, attributes`)
  into an OTLP/HTTP JSON logs request, grouping records with identical resources. The event name
  goes into `eventName` and attribute `event.name`.
- R4.4 The default `otlp_logs` template produces a `dash0.deployment` record.
- R4.5 The encoder sets resource attribute `forest.organisation` to the integration's organisation
  on every resource, overwriting the mapping, so no organisation can emit records attributed to
  another.

### 5. Ingestion and delivery
- R5.1 For each org with an enabled event sink integration, Forage keeps a durable Forest
  subscription `forage-integrations` on `resource_type = integration_event`.
- R5.1a If that subscription exists with another status or other filters, Forage repairs it.
- R5.2 Each event becomes one delivery per matching enabled integration before the subscription
  is acknowledged. A delivery is a mire aggregate (`forage-event-delivery`) whose id is derived
  from integration and event, so a replayed event enqueues nothing. Unknown schemas are logged and
  acknowledged.
- R5.3 Outcome classification: 2xx delivered; 408, 429, 5xx and network errors retry with
  exponential backoff (30 s to 30 min, jittered, `Retry-After` honoured) until 24 h after the
  first attempt, then failed; other 4xx and mapping errors fail without retry; a skip is `skipped`.
- R5.4 `last_error` is at most 500 characters and holds no response body or secret.
- R5.5 Due deliveries are claimed from the `event_deliveries` read model with `SKIP LOCKED` and a
  lease (claim count, lease token, lease expiry; queue columns, not rebuilt from events). An outcome
  is recorded only while its worker still holds the lease. One delivery's failure does not stop
  others; after 100 claims without an outcome a delivery fails without sending.
- R5.6 Only a sink Forest no longer has fails a delivery; Forest being unavailable retries it.
- R5.7 Terminal deliveries leave the read model after `FORAGE_EVENT_DELIVERY_RETENTION_DAYS`
  (default 30); the event streams are kept.

### 6. UI
- R6.1 Install page lists "Event sink" when the org has at least one sink.
- R6.2 Detail page shows the sink, filters, mapping editor, preview, send test and deliveries.
- R6.3 Preview maps one of the latest 20 Forest integration events (or a fixture when none) and
  shows the payload or error plus captured prints. It sends nothing.
- R6.4 Send test enqueues one test delivery with `forest.test=true` added to each record's attributes.
- R6.5 Deliveries show the latest 50 rows: event, status, attempts, next attempt, last error; failed
  and skipped rows can be resent.
- R6.6 Create, update, send test and resend re-read the admin role from Forest. Redirects carry
  error codes, rendered as fixed messages, never caller-supplied text.

## Non-goals (phase 1)
`http_json` sinks, alerting on stuck deliveries, exactly-once delivery.
