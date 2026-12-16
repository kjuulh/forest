---
type: Decision
title: Terraform state bodies live in versioned object storage
description: Protected Terraform state keeps its writer, locks and history in PostgreSQL and publishes only references to verified ciphertext versions.
resource: https://github.com/understory-io/forest/blob/main/apps/forest/crates/forest-server/src/destinations/terraformv1.rs
tags: [terraform, state, persistence, security]
status: draft
generated: { by: claude-code/openai-codex-gpt-6.2-sol, at: 2026-12-10T14:16:26Z }
---

Status: historical design (ENV-3, contracts C3 and C5). The backend was
fixture-only and is no longer served by forest-server. Existing migrations
remain; a database with protected state is rejected on upgrade, not converted
to ordinary Terraform state.

## Context

`TerraformStateStore` in `destinations/terraformv1.rs` reads and writes plaintext `terraform_states.content`; locks and legacy binding ownership live in `terraform_state_locks` and `terraform_state_bindings`. That puts state bodies in database copies. The separate release artifact client in `object_store.rs` is not the state trust boundary.

## Decision

**The Forest-owned SQL state gate decides which bytes are state; the protected object store holds only sealed bytes.** A gate transaction checks live authority and fences the writer, epoch, lock and expected head. It commits the head and retry receipt with the facts staged in the shared outbox. Mire records those facts on `project/<project UUID>` as audit history, not as the source of authorization. This replaces the earlier plan for a fence inside a mire transaction and does not depend on mire allowing caller-owned transactions.

The gate authorizes release of an exact reference before decryption or delivery. Mire stays in Forest's database so Mire history, the gates, the outbox and Terraform state share one snapshot. Restore freezes publication until `transition_writer` and holds affected state scopes pending provider reconciliation. Follow [Protected Terraform state storage](/architecture/terraform-state-envelope-storage.md) for lock order, publication, retention and restore.

Only a process with both the approved scope key and the class wrapping key can open state. The object client uses refreshable task-role credentials for dedicated, class-isolated buckets, not static release artifact keys. A database-only disclosure does not disclose protected bodies. This does not defend against an authorized reader, a compromised Forest runtime or copies made before conversion.

A server feature flag defaults to off. Unprotected scopes keep the legacy path; a protected scope is held when the flag is off, never reopened to plaintext. Wave 1 exercises the protected path only in fixtures; it does not switch a live writer. Grants, runner isolation, old-row conversion and UI are separate work. Once a scope has published protected state, rollback uses a compatible encrypted reader or keeps the scope held.
