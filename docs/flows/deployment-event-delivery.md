---
type: Flow
title: Deployment event delivery
description: A Terraform rollout becomes one integration event that each matching org event sink delivers at least once.
resource: https://github.com/understory-io/forest/blob/main/apps/forage/crates/forage-server/src/integration_events.rs
tags: [flow, integration-events, forage, forest-server]
status: stable
generated: { by: claude-code/claude-opus-5-5, at: 2026-12-02T14:40:00Z }
---

Why it is shaped this way: [Integration events](/decisions/integration-events.md).

1. **Classify.** A deploy-mode release reaches the Terraform destination.
   - With a plan stage, it restores the approved plan.
   - Without one, it runs `plan -out`.
   - It then reads `terraform show -json`, and `change_evidence::classify` (`apps/forest/crates/forest-server/src/services/change_evidence.rs`) decides none, infrastructure or rollout.
   - **Before** the apply, it records `EvidenceRecorded` on the release's `forest-release-integration` stream (`domains/release_integration.rs`). The release log prints `forest: this apply is classified as …`.
2. **Record the outcome.** The release commits `release.succeeded` or `release.failed` as before, with nothing about integrations in that transaction.
   - `IntegrationEventRecorder` (`services/integration_events.rs`) wakes on the release-status NATS message, and polls every 30 s as the backstop.
   - It records `DeploymentRecorded` for each finished release whose evidence is a rollout and which ran in deploy mode. The event id is derived from the release and outcome, and `occurred_at` is the release's completion time.
   - A repeat is a no-op, so a lost message or a crashed replica delays the event and never drops it.
   - The projection writes `integration_events`, and, only when that row is new, an `org_events` row with `resource_type = integration_event` carrying the payload.
3. **Ingest.** Forage's ingester (`apps/forage/crates/forage-server/src/integration_events.rs`) runs only when `FORAGE_EVENT_SINKS`, `DATABASE_URL` and `FOREST_SERVICE_ACCOUNT_API_KEY` are set; it calls Forest as that service account.
   - On start it first copies any event sinks still stored in Forage's `integrations` table to Forest with `ImportEventSink`, keeping their ids, and only then consumes events ([Event sinks are owned by Forest](/decisions/event-sinks-in-forest.md)). Undelivered events wait in the durable subscription meanwhile.
   - It reconciles every 60 s which organisations have an enabled event sink, from `ListEventSinks` across organisations.
   - For each one it ensures a durable Forest subscription `forage-integrations` (repairing its status or filters if they were changed), and reads it with `SubscribeDurable`.
4. **Enqueue, then acknowledge.** For each event, Forage asks Forest which enabled sinks' filters match (`ListEventSinks` with `matching`), records one delivery per sink in one transaction, and only then calls `AcknowledgeEvents`. If Forest cannot answer, the event is not acknowledged and is read again.
   - A delivery is a mire aggregate (`forage-event-delivery`). Its id is derived from integration and event, so a crash before the acknowledgement replays the event and enqueues nothing new.
   - The `event_deliveries` table is its read model, written in the same transaction at the stream version.
5. **Deliver.** The delivery worker claims due deliveries from the read model (`FOR UPDATE SKIP LOCKED`), each with a lease, and processes each one:
   1. Read the sink's definition from Forest by id (`GetEventSink`). A deleted sink fails the delivery; Forest being unavailable retries it. Run its Rhai mapping on the event.
   2. Wrap the result for the sink kind; `otlp_logs` builds an OTLP/HTTP JSON logs request and stamps `forest.organisation` on every resource.
   3. Resolve the sink's credential, one of its organisation's secrets, with `ResolveSecret` as Forest's service account (purpose `integration:<id>/delivery:<id>`, 10 s deadline), and POST with a 10 s timeout.
6. **Record.** Each attempt is recorded as an event on the delivery's stream, but only while the worker still holds its lease:
   - 2xx → `delivered`;
   - 408, 429, 5xx, a network error or an unavailable Forest → `retrying`, with 30 s–30 min jittered backoff and `Retry-After` honoured, for up to 24 h;
   - other 4xx, a mapping error, or a credential Forest refuses or doesn't have → `failed`;
   - a script returning `()` → `skipped`;
   - 100 claims without a recorded outcome (a worker crashing on the delivery) → `failed`.
   Admins see the deliveries on the integration's page and can resend failed or skipped ones. Terminal deliveries leave the read model after the retention period; their streams are kept.
