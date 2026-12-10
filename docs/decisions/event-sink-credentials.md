---
type: Decision
title: Event sink credentials
description: An event sink integration names one of its organisation's own secrets as its credential, resolved per send by Forest's service account; operator sink config holds no credentials.
resource: https://github.com/understory-io/forest/blob/main/apps/forage/crates/forage-server/src/forest_secrets.rs
tags: [secrets, integrations, forage]
status: stable
generated: { by: claude-code/claude-opus-5-5, at: 2026-12-02T13:07:36Z }
---

**Each event sink integration picks one of its organisation's own secrets as its Credential. Forage resolves it with `ResolveSecret` as Forest's service account, at the moment of sending, for that organisation only. Operator sink configuration says how a credential is sent, never which one.**

## Context

The first version bound `secret://` references to AWS Secrets Manager secrets through an operator variable, `FORAGE_SECRET_BINDINGS`. Kasper (2 Dec 2026) chose a GitHub-Actions-style store built into Forest instead ([Org secret store](/decisions/org-secret-store.md)). With that store, credentials belong to the organisation that uses them, not to the operator.

## Decision

- **Operator sinks.** `FORAGE_EVENT_SINKS` defines a sink's endpoint, fixed headers, organisations and an optional `auth`:
  - `{"scheme": "bearer"}` sends `Authorization: Bearer <credential>`, or uses `header` instead of `Authorization`;
  - `{"scheme": "plain", "header": "<name>"}` sends the credential as-is.

  It names no secret. The old `bearer_secret` key is rejected at startup.
- **Integrations.** An `event_sink` integration's config holds `credential`, the name of one of its organisation's secrets. When the sink has `auth`, saving requires a credential that exists in the organisation's secret list. The form offers those names only.
- **Resolution.** For each delivery, the worker calls `ResolveSecret(organisation = the integration's organisation, name, purpose = integration:<id>/delivery:<id>)`, using `test-delivery` for tests, with Forest's service-account token.
  - Values are not cached, so each send is one audited resolve.
  - `NotFound`, `PermissionDenied`, `Unauthenticated`, `FailedPrecondition` and `InvalidArgument` fail the delivery: a retry cannot fix them. Any other error, including Forest being unreachable or a 10 s deadline passing, retries like a network error.
- **Handling.** The value is held in a redacting type and set as a sensitive header. It is never logged, stored in a delivery row, shown in the UI or passed to the mapping.
- **Removed.** `FORAGE_SECRET_BINDINGS`, the AWS Secrets Manager backend, its dependencies, and the Forage-only Secrets Manager secret.

## Consequences

- An org admin rotates a token by replacing the secret's value on the Secrets page; the next delivery uses it.
- Any integration in an organisation may name any of that organisation's secrets. Per-integration use policy is future work in [Org secret store](/decisions/org-secret-store.md).
- Each delivery is one gRPC call to Forest before the HTTP send. That is acceptable at deployment-event volume.
