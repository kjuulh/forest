---
type: Decision
title: Terraform state bodies live in versioned object storage
description: Protected Terraform state keeps its writer, locks and history in PostgreSQL and publishes only references to verified ciphertext versions.
resource: https://github.com/understory-io/forest/blob/main/apps/forest/crates/forest-server/src/destinations/terraformv1.rs
tags: [terraform, state, persistence, security]
status: draft
generated: { by: claude-code/openai-codex-gpt-6.2-sol, at: 2026-12-10T14:16:26Z }
---

Status: accepted build direction (ENV-3, contracts C3 and C5); not implemented or deployed by this record.

## Context

`TerraformStateStore` in `destinations/terraformv1.rs` reads and writes plaintext `terraform_states.content`; locks and legacy binding ownership live in `terraform_state_locks` and `terraform_state_bindings`. That puts state bodies in database copies. The separate release artifact client in `object_store.rs` is not the state trust boundary.

## Decision

**PostgreSQL decides which bytes are state; the protected object store holds only sealed bytes.** A per-scope mutation stream owns the head, lock generation and writer mode; its inline projections index committed versions. A separate access audit stream cannot widen permissions or invalidate mutation compare-and-swap. Follow [Protected Terraform state storage](/architecture/terraform-state-envelope-storage.md) for publication and retention invariants.

The mutation and audit streams share the C1 partition key. Attempt status and receipts follow the events, not independently written rows. The live grant and lease recheck uses a typed SQL fence within mire 0.7's command transaction. When ENV-2/5 move that authority into the C1 partition for mire 1.0, the append checks it alongside the mutation stream. Lease expiry remains part of the fence; a matching stream version alone is not authorization.

Only a process with both the approved scope key and the class wrapping key can open state. The object client uses refreshable task-role credentials for dedicated, class-isolated buckets, not static release artifact keys. A database-only disclosure does not disclose protected bodies. This does not defend against an authorized reader, a compromised Forest runtime or copies made before conversion.

A server feature flag defaults to off. Unprotected scopes keep the legacy path; a protected scope is held when the flag is off, never reopened to plaintext. Wave 1 exercises the protected path only in fixtures; it does not switch a live writer. Grants, runner isolation, old-row conversion and UI are separate work. Once a scope has published protected state, rollback uses a compatible encrypted reader or keeps the scope held.
