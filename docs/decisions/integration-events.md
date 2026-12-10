---
type: Decision
title: Integration events
description: Forest publishes its own versioned events about what it did; org integrations translate them with Rhai, delivered at least once.
resource: https://github.com/understory-io/forest/blob/main/apps/forest/crates/forest-server/src/services/integration_events.rs
tags: [integration-events, integrations, dash0, rhai]
status: stable
generated: { by: claude-code/claude-opus-5-5, at: 2026-12-02T14:40:00Z }
sources:
  - id: dash0-deployment
    title: Dash0 deployment event conventions
    resource: https://www.dash0.com/docs/dash0/opentelemetry/semconvs/events/deployment
  - id: tf-actions
    title: Terraform actions
    resource: https://developer.hashicorp.com/terraform/language/invoke-actions
---

**Forest owns the facts about what it did, as its own versioned events. Third-party tools get those facts through org integrations that translate an event with a Rhai script. No vendor shapes Forest's model.**

## Context

The prompt was a Dash0 deployment marker on dashboards. Dash0 expects one event per completed deployment, carrying the actual outcome[^dash0-deployment].

Options considered (2 Dec 2026):
- **A Terraform action in each component.** Rejected:
  - Forest runs OpenTofu 1.12.6, which rejects `action` blocks.
  - Actions have no state and no delivery ledger[^tf-actions].
  - Tag or scaling updates would trigger them too.
- **A Forest-level dispatcher.** Chosen.

Kasper set the direction: "our own integration-events based design, independent, because forest is more or less independent", pluggable into third-party tools, with the mapping configured as Rhai in the Forest UI.

## Decision

1. **The event.** `forest.integration_event.v1` is recorded by forest-server on a `forest-release-integration` mire stream, one per release ([Persistence on mire](/decisions/persistence-mire.md)).
   - It carries organisation, project, environment, destination, release identity, version, revision, actor, error and change evidence.
   - It is announced to durable subscribers as an org event with `resource_type = integration_event`.
   - Recording happens **after** the release outcome commits, never inside it, so it can't block or fail a release. A recorder wakes on release-status messages and polls, so a lost message or a crashed replica delays an event but never loses it. (The first version wrote it inside the release transaction behind a savepoint. The review showed a failure there dropped the event silently.)
2. **Only real rollouts produce one.**
   - Before applying, the Terraform destination classifies the plan (`terraform show -json`), keeping attribute names only, never values.
   - A rollout is a create or update of a workload resource beyond `tags`/`tags_all`. The workload types are listed in the [reference](https://github.com/understory-io/forest/blob/main/apps/forest/docs/docs/reference/integration-events.md).
   - Plan stages, no-op, tag-only and infrastructure-only applies write nothing.
   - A failed apply of a rollout writes `deployment.failed`.
   - Unplanned deploys run `plan -out` → `apply <plan>` so the evidence exists.
3. **Event sinks are per organisation, defined in Forest and delivered by Forage** ([Event sinks are owned by Forest](/decisions/event-sinks-in-forest.md)). A sink combines:
   - an operator-defined sink: endpoint, fixed headers and auth scheme, offered only to the listed organisations;
   - a credential, the name of one of the organisation's own secrets;
   - a Rhai mapping;
   - filters.

   The mapping runs sandboxed: no modules, 100k operations, size caps, a 50 ms deadline. It never sees credentials; see [Event sink credentials](/decisions/event-sink-credentials.md).
4. **Delivery is at-least-once** (Kasper's pick: a rare duplicate Dash0 marker is acceptable).
   - Forage turns each event into one delivery per matching integration before acknowledging the durable subscription. Deliveries are mire aggregates (`forage-event-delivery`) with an id derived from integration and event, so a replayed event enqueues nothing.
   - Workers lease due deliveries and retry 408/429/5xx/network failures with backoff for 24 h; an outcome is recorded only while its worker holds the lease.
   - The OTLP encoder stamps `forest.organisation` on every resource, so a shared sink cannot be fed records attributed to another organisation.
   - One sink's failure never affects a deploy or another sink.
5. **Identity.** One event per release and outcome. The aggregate records nothing once an outcome exists, and the event id is a UUIDv5 of release and outcome, so a retry or a rebuild yields the same id. A redeploy of the same image is a new release, so it gets a new event.

## Consequences

- Dash0 is one mapping on a generic `otlp_logs` sink. Other tools are new sinks or scripts, not new Forest code.
- Exactly-once delivery is not claimed. A timeout after the sink accepted a request is retried and may duplicate a marker.
- The current Terraform destination's classification is what "deployed" means. Infrastructure-only changes write no deployment event.
- Events from the human notification stream (Slack) are unchanged and remain lossy. They are not used for integrations.

How it runs end to end: [Deployment event delivery](/flows/deployment-event-delivery.md).

[^dash0-deployment]: Dash0 deployment event conventions, "Emission guidance"
[^tf-actions]: Terraform actions: actions do not affect resource state
