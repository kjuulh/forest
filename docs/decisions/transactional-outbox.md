---
type: Decision
title: One transactional outbox relays Forest facts into mire
description: A producer stages a fact in its own SQLx transaction; one relay appends it to its mire stream in staged order, under the fact's id, parks a conflicting stream without skipping it, and deletes the row only after mire has it.
resource: https://github.com/understory-io/forest/tree/main/apps/forest/crates/forest-features/src/commands/relay_outbox
tags: [persistence, mire, outbox, postgres]
status: draft
generated: { by: claude-code/claude-opus-5-5, at: 2026-12-16T13:00:00Z }
---

Some Forest changes commit in a plain SQLx transaction but must also become events on a mire stream: protected Terraform state's writer changes, B1 notices, coordinator triggers, and mire-next's relay. Writing the event directly needs a mire `TransactionScope` around the caller's transaction, and mire 1.0 removes caller transactions. One shared outbox serves them all, so each producer doesn't build its own.

## Shape

Layering (agreed with forest-features): the outbox SQL is in `forest-persistence::outbox`, the `MireAppend` port in `forest-infrastructure::ports`, and the relay is a command feature, `forest-features/src/commands/relay_outbox/`. Its `wake.rs` follows notifications and its `cron.rs` sweeps. `forest-server` only starts both.

- **Stage.** `stage` takes the caller's open transaction (`&mut Transaction`), so the outbox row commits or rolls back with the change it describes. It inserts a `forest_outbox` row and sends a payload-free notification on the one `forest_outbox` channel (`CHANNEL`), delivered only on commit. The row id is the fact's event id. It must be deterministic for the fact, so staging the same fact again while its row is still in the outbox keeps one row.
- **Staging order is commit order.** A row's `seq` is assigned when it is inserted, not when it commits. If two producers staged to one stream in overlapping transactions, the later `seq` could commit first, and the relay would append it first. So `stage` takes a transaction-scoped lock on the stream before inserting: a second producer staging to that stream waits until the first commits or rolls back. Producers keep the transaction short after staging. A producer that already holds a per-stream writer lock across stage and commit, such as StateGate's row `FOR UPDATE`, is serialised twice, harmlessly.
- **One address per stream.** A stream name is bound to exactly one `StreamAddress`: its partition and category. While a stream has pending facts, `stage` refuses one for another partition or category with `StageError::AddressConflict`. The relay enforces it again: an append batch never crosses an address change, and a row whose address differs from the facts before it is parked ("stream address changed") and alerted, never rerouted. The binding covers pending facts; a producer keeps a stream's address fixed for the stream's life.
- **Claim.** The relay claims one stream's rows in staged order with `FOR UPDATE SKIP LOCKED` and a lease. Only a stream's oldest row can start a claim, so concurrent relays never split a stream or reorder it, and other streams proceed in parallel. Outcome writes (acknowledge, park, back off, observe) succeed only while the lease still holds.
- **Expected versions.** A row may carry the stream version it expects; `0` requires a new stream. An append batch extends only while each row's expected version follows from the first's.
- **Any-version rows.** Before the first append, the relay records the stream's current version on the rows (`observed_version`) and appends at exactly that version. If the lease is gone when it records, it abandons the batch. A relay whose lease expired mid-append therefore conflicts with the relay that took over and finds that write, instead of appending a second copy. A conflict caused by another writer re-observes the version and retries. It does not park, because the producer asked for no particular version.
- **Parking.** A conflict is decided by the first fact not yet in mire, not by the batch's first row: if that fact carries its own expected version it parks; if it is an any-version fact it retries at the stream's new version, even behind an exact-version fact just settled. So does an event type no producer registered. The adapter decides only by re-reading the attempted range *after* the failed compare-and-set, so a fact another relay committed during the race is settled, never parked. A parked row stops its stream, and only its stream, until an operator releases it; nothing behind it is skipped. A failed append backs the stream off by `2^attempts` seconds, capped at five minutes.
- **Idempotency.** The relay always appends at an exact version: the producer's expected version, or the recorded `observed_version`. On mire 0.7 every write is a compare-and-set, so an earlier attempt can only have written the range directly after that version. After a failed write, the adapter reads exactly that range (at most the batch's size, whatever the stream's length) and checks each fact's id at its position. It acknowledges the confirmed prefix, appends only the rest, and reports a conflict only for what is not there. The id travels in event metadata (`event_id`) as a marker for that lookup; it is not a mire receipt. On mire 0.8, each fact is its own append request whose `RequestId` is the row id, so dedupe holds per fact even when the relay batches facts differently between attempts. No code touches `es_*` tables.
- **Port.** `MireAppend::append` takes a `StreamAddress` (partition, stream, category), the exact version to append after, and the batch with ids. `MireAppend::version` reads a stream's version at the same address. The partition is the producer's (`partition_key`, for example `project/<UUID>`), carried through the claim, and is independent of the stream name; mire 0.7 ignores it. mire-next replaces the 0.7 adapter with a 0.8 one without touching producers or the relay.
- **Metrics.** `forest.outbox.oldest_pending_age` (seconds), `forest.outbox.pending` and `forest.outbox.parked_streams` are gauges. They are recorded after every drain pass, which is bounded to 200 batches, and on every sweep tick before it drains, so they stay current under constant load. `forest.outbox.appended`, `forest.outbox.retries` and `forest.outbox.parked` are counters. Per-stream lag comes from the bounded diagnostic `PgOutbox::lagging`, and parked rows from `PgOutbox::parked`, rather than metric labels, because stream ids are unbounded.

## Exception to tenant-leading keys

Forest tables lead their keys with the organisation ([persistence rules](/architecture/persistence.md)). `forest_outbox` does not, by decision:

- One cross-tenant system relay drains it by stream. Its claim index is `(stream, seq)`, because it orders and locks within a stream.
- `id` is mire's global event id, which is also the 0.8 request id. It is unique on its own, so the primary key is `id`.
- `tenant_id` is a column for operators. It is never used for authorization, and no tenant-scoped read goes through this table: producers authorize before they stage, and readers read mire streams.

## What callers must not stage

A staged payload becomes an event, and the event log is never rewritten. Callers stage only what the stream's readers need: never bodies, credentials, raw errors or plaintext digests ([persistence rules](/architecture/persistence.md)). `last_error` stores only the relay's fixed reasons, never provider text.

## Limits

- mire 0.7 records an event type as a `&'static str`, so producers register their event types (`EventTypes`) when the relay is built.
- Staging an id again after the relay appended and deleted its row is a new fact, and may be appended again. A producer that can retry after that point dedupes on its own authority record.
- Releasing a parked stream retries the same row. An operator resolves the conflict first; releasing without that parks the row again.
- The protected state producer registers its event types and starts `follow` and `sweep` together when the protected backend is installed and enabled. This does not enroll any live bindings.
