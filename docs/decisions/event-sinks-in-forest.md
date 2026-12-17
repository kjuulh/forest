---
type: Decision
title: Event sinks are owned by Forest
description: Organisation event sink definitions are a forest-server mire aggregate behind an EventSinkService gRPC API, so Terraform can manage them; Forage reads them from Forest and keeps delivery, preview and the delivery log for now.
resource: https://github.com/understory-io/forest/blob/main/apps/forest/crates/forest-domain/src/event_sinks/mod.rs
tags: [integrations, event-sinks, forage, forest-server, mire, terraform]
status: stable
generated: { by: claude-code/claude-opus-5-5, at: 2026-12-03T22:00:00Z }
---

**An organisation's event sinks (where integration events go, which ones, and how each is mapped) are defined in Forest. Forage reads them from Forest. Forage still delivers, previews and records deliveries.**

## Context

Event sinks started as Forage `event_sink` integrations: rows in Forage's `integrations` table, sealed with KMS ([Forage integration configs are sealed with KMS envelope encryption](/decisions/forage-integration-config-encryption.md)). The only way to change one was Forage's browser form. Teams manage the rest of Forest's configuration with the in-repo provider ([Terraform provider for Forest](/decisions/terraform-provider.md)) and asked for the same here.

Kasper decided (3 December 2026) that sink definitions move into Forest. He also set the general direction: **Forage state and logic move into Forest; Forage is the UI.** A sink definition holds no secret material, since its credential is the name of an organisation secret ([Event sink credentials](/decisions/event-sink-credentials.md)). So it can live in events.

## Decision

- **Aggregate.** `forest-event-sink` (`apps/forest/crates/forest-domain/src/event_sinks/mod.rs`), one stream per `<organisation>/<name>`. Both names exclude `/`, so the id is injective.
  - The events are `Created`, `Configured` and `Deleted`. `Created` and `Configured` carry the whole definition, never a change to it: sink kind, credential name, filters, Rhai mapping, enabled.
  - An unchanged update records nothing, so the stream grows only with real edits. It has no snapshot.
  - The read model is `event_sinks`. A deleted sink keeps its row, so its id stays reserved.
  - Writes go through `forest-features` commands and `forest-pipeline`'s `record_in`, with `apps/forest/crates/forest-persistence/src/projections/event_sinks.rs` applying each event inline in the same transaction.
- **API.** `EventSinkService` (`apps/forest/interface/proto/forest/v1/event_sinks.proto`).
  - Create, update and delete need an organisation admin. Get and list need a member. Service accounts and app tokens follow the usual rules in `grpc/authorize.rs`.
  - Create is idempotent for an identical definition, and a different one is `ALREADY_EXISTS`. Update takes partial fields and an optional `expected_revision`; a stale revision is `ABORTED`. Concurrent writers are rejected by optimistic concurrency and never retried.
  - `ListEventSinks` with an empty organisation lists every organisation's sinks, for service accounts only. With `matching` set, it returns only enabled sinks whose filters match one event.
- **Validation lives in Forest.** On every write Forest checks:
  - the name and sink-kind grammar;
  - the filters: trimmed and de-duplicated, with `*` allowed only as a trailing `.*` on event types;
  - that the mapping compiles, with the same Rhai limits Forage runs it under (`apps/forest/crates/forest-domain/src/event_sinks/mapping.rs`);
  - that the credential names an existing secret of the organisation.

  Writes are admin-only, so the restricted-secret rule destinations apply (`require_admin_for_restricted_secrets`) is always met.
- **Filter matching lives in Forest.** Forage's ingester asks `ListEventSinks(matching = event)` which sinks want an event, instead of matching locally.
- **Import keeps ids.** Forage's delivery rows are keyed by the integration id. `ImportEventSink` creates a sink with a given id, and only a service account may call it.
  - **Why service account only:** an admin who could choose ids could reuse another sink's id and attach to its delivery history.
  - Forage's one-time migration holds the service-account key already.
  - Importing an id the sink name has had before records nothing, even after a delete, so a repeated migration cannot resurrect a sink an admin removed. An id held by any other sink is refused.
- **Secret usage.** A secret's `used_by` lists the event sinks that send it (`kind = "event_sink"`, `key = "credential"`).

## What stays in Forage, and why

- **The sink-kind registry (`FORAGE_EVENT_SINKS`).** It holds the endpoints, fixed headers and auth scheme that delivery needs, and delivery stays in Forage for this change. Moving the registry would need a new forest-server setting in the infrastructure repository, a coordinated deploy, and an RPC for Forage to read endpoints back. That is half of moving delivery. Until then, Forest checks only the grammar of `sink`. Forage shows a sink whose kind it does not offer the organisation as unavailable, and fails its deliveries with "the sink '…' is not offered to this organisation".
- **Delivery, preview, send-test and the delivery log** (`forage-event-delivery`). They run the mapping on real events and talk to sinks. They can follow later: Forage reaches definitions only through Forest's API.

## Consequences

- A sink is a Terraform resource (`forest_event_sink`) like a destination or a secret.
- Forest compiles the mapping, so a syntax error fails `terraform apply` rather than every delivery. Running it against an event (Preview) still happens in Forage.
- Forage's `integrations` table keeps the old `event_sink` rows until a later cleanup, but stops reading them once they are imported.
