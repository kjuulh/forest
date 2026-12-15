---
type: Decision
title: Terraform state publication and collection share a fence
description: A per-binding SQL gate commits verified object references, retry receipts and audit facts, and fences expired attempts before collection.
resource: https://github.com/understory-io/forest/blob/main/apps/forest/crates/forest-persistence/src/terraform_state.rs
tags: [terraform, state, persistence, security]
status: draft
generated: { by: omp/openai-codex-gpt-6.2-sol, at: 2026-12-15T12:00:00Z }
---

Status: fixture-only. No binding is activated by the migration or server flag. See the [updated protected storage design](https://github.com/understory-io/forest/pull/466).

**A state attempt is never both publishable and collectable.** The immutable project–destination binding and its attested class select the writer, authorization and object namespace. The native locator only finds that binding; it does not select keys or grant access. Legacy body and lock transactions, including cleanup, hold a shared advisory lock keyed by locator. Enrollment takes the exclusive lock before inserting the marker and refuses while a legacy lock remains. A registered locator never falls back to plaintext, even with protected storage disabled.

`StateGate` is a repository over `StateGatePort`; its PostgreSQL implementation owns the SQLx transaction, and the authority seam cannot commit independently. It owns reservations, committed exact object references, keyed retry receipts and collection decisions. Lock order is grant or assignment `FOR SHARE` → release `execution_gate` `FOR SHARE` → state gate `FOR UPDATE` (`FOR SHARE` for plaintext release). Revokers take the conflicting authority lock first; collection has no authority row and starts at the execution gate. On main, the execution-gate slot is reserved and the protected path accepts only fixture authority. The future execution-target join, including for collection and access outcomes, belongs before the state lock. On `mire-next`, the C1 scope's attested organisation, project and destination identify the execution gate. Resolve the canonical organisation name in the same SQL transaction or from an immutable mapping, never a cache: a rename must not route a scope to a different gate.

Publication rechecks live authority, epoch, lock, writer generation and expected head. A lost commit acknowledgement is reconciled against the current receipt, not retried as a fresh append.

Protected force-unlock needs a separate unlock grant, the exact lock ID and generation, and transactionally fenced proof that the old writer's job lease is gone. That authority is exercised in fixtures. The existing production operator force-unlock remains held for protected locators.

The gate stages mutation and access-audit facts in two streams per C1 scope on `project/<project UUID>`, through the [shared outbox](transactional-outbox.md). Every producer serializes staging per stream from before sequence allocation through SQL commit. Otherwise a relay could see a later row while an earlier one is still uncommitted. The state gate's exclusive lock serializes mutations; a read's `FOR SHARE` lock does not serialize it against other reads, so staging also locks the audit stream's cursor through commit. Each cursor supplies the next exact expected Mire version, even after the relay acknowledges and deletes earlier rows. A deterministic event ID derives from the stream, epoch and expected version. The relay starts only with an installed, enabled protected backend; this change does not install one on a live server.

Protected HTTP handlers admit the caller before parsing parameters or reading a request body. The gate rechecks live authority transactionally, including lease expiry after waiting on the audit staging locks and immediately before committing read authorization. An unknown commit outcome returns no body and never starts decryption. Completing a response does not prove receipt by a client. The relay and Mire history are not the authority.

I/O and collection require a `reconciled` gate. `FOREST_PROTECTED_STATE_GC_ENABLED` defaults to `false` and is for isolated fixtures only: collection is unsafe before ENV-7 can prove abandonment across the restore boundary. A restored `pending` row alone is not that proof. A collector pass examines at most ten attempts in the current epoch, and pins the exact abandoned version before deletion. A reservation expires after five minutes; collection waits at least another 168 hours. A missing committed object is an integrity failure, never an empty state.

The S3 and envelope wrappers have off implementations that refuse without opening a client. With protected state off, the server does not resolve a protected request or start its relay or collector. The legacy transaction still uses the locator fence; omitting it would allow registered scopes to fall back to plaintext.

**Restore requirements.** The Mire store, execution and state gates, outbox, and Terraform state and lock tables stay in one Forest Aurora database and share one snapshot and point-in-time recovery timeline. Moving Mire to another database would break this guarantee. Before starting any protected request or collection workers on a restored database, the restore workflow calls `hold_after_restore`: one SQL change sets the gate to `held`, advances its epoch, clears the lock, and rotates writer generation. Old authority and attempts cannot cross epochs. No production restore orchestration or reopening path is installed here. Mire publication stays frozen until the old writer is excluded and an operator runs `transition_writer`. A held scope stays blocked until its history and receipts reconcile with the provider, its head matches Mire history, and the plan is refreshed.

This change does not install live grants, activate a scope, migrate old rows or reclaim committed objects. A database-only disclosure does not expose protected bodies through these new rows; existing plaintext rows and backups are unchanged. Only a compatible encrypted reader can serve a protected binding during rollback. Otherwise keep it held.
