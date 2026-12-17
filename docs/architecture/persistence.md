---
type: Architecture
title: Persistence
description: How forest and forage store state - mire event sourcing by default, the few deliberate raw-table exceptions, and the PostgreSQL rules every table follows.
resource: https://github.com/understory-io/forest/blob/main/apps/forest/crates/forest-server/src/event_store.rs
tags: [persistence, mire, postgres, event-sourcing]
status: stable
generated: { by: claude-code/claude-opus-5-5, at: 2026-12-02T14:00:00Z }
sources:
  - id: mire
    title: mire event store
    resource: https://crates.io/crates/mire
---

**State that matters is event-sourced with mire**[^mire]. Plain tables exist only as projections of streams, as secret material that must be destroyable, or as the few documented exceptions below. Decided in [Persistence on mire](/decisions/persistence-mire.md).

## Where the code lives

| | forest-server | forage |
|---|---|---|
| Events, aggregates, commands | `apps/forest/crates/forest-domain/`, still moving: forest-server's `src/domains/` holds the rest until its slice | `apps/forage/crates/forage-core` (delivery aggregate) |
| Write path (decide → record → save → project in one scope) | `apps/forest/crates/forest-pipeline/` for the commands that have moved (including policy scripts, triggers and apps); `services/*_aggregate.rs`, `secrets.rs`, `services/integration_events.rs` for the rest | `forage-db` |
| SQL of the moved read models and plain-SQL registries | `apps/forest/crates/forest-persistence/` | `forage-db` |
| Migrations | `apps/forest/crates/forest-server/migrations/` | `apps/forage/crates/forage-db/src/migrations/` |

The two apps have **separate databases**. Forage never reads forest-server's tables; it goes through forest-server's gRPC API.

## The write path

One unit of work per command:

1. Load the aggregate.
2. Decide with a pure `mire::Command`. "Already satisfied" returns no events, which makes retries safe.
3. Record the events and save them once.
4. Apply each event's projection at its stream version, and write any side tables in the same `TransactionScope`.
5. Commit.

- Do slow I/O (KMS, HTTP, other services) **before** opening the scope. Optimistic concurrency then rejects a racing writer, which is reported as a conflict, never retried automatically.
- `UpdateProject` spans more than one resource. It holds the project row lock and uses one `CommandBatch` for project fields, preset ownership, release pipelines, and each trigger and policy append and projection. The batch shares the pipeline's normal append-and-project path; nobody commits it until all effects have succeeded. See [Project updates and preset resources commit together](/decisions/update-project-presets.md).
- Rebuildable read models guard writes by `stream_version`: replay or an older event cannot move a row backwards. Existing projections that cannot meet that contract are listed below.
- A moved projection uses `mire::TransactionalEventHandler`; `CommandPipeline` runs it inline today at each event's stream version. Only a replay-safe handler can register with a `ProjectionRunner`. Reads a command needs before it decides sit behind a read model in `forest-persistence`, never an ad-hoc query.
- Stream ids are injective. Use `{org}/{name}` only where `/` cannot occur in either part, otherwise a UUID. Categories are named `<app>-<thing>` (`forest-org-secret`, `forest-release-integration`, `forage-event-delivery`).
- A stream that grows without bound implements `mire::Snapshot` from day one. A bounded stream says why in its doc comment.
- Most forest-server projections are inline. The [release display projection](/decisions/release-intent-shadow-projection.md) uses a `ProjectionRunner` and a durable scan cursor per generation.
- A change committed in a plain SQLx transaction that must also land on a stream stages it in the [shared outbox](/decisions/transactional-outbox.md); a relay appends it in staged order under the fact's id.
- Changes to the legacy release display append [transactional notices](/decisions/release-intent-display-notices.md). The notice is an invalidation, not an aggregate event: rebuilding the display requires the authoritative rows as well as the stream.

## Read-after-write inventory

A command that answers with a row it has just projected is reading its own write, which only works
while the projection runs in the command's transaction. Each one is marked
`// read-after-write:` in its handler and listed here, and switches to the command result or an
aggregate load when that projection becomes asynchronous.

| Command | Reads back | Switches to |
|---|---|---|
| `RetirePolicyScript` | `PolicyScripts::get(..)` for the record it just retired | the command result, or the aggregate it loaded |
| `CreateTrigger` | `Triggers::get_by_name(..)` for the row it just inserted | the command result, or the aggregate it loaded |
| `UpdateTrigger` | `Triggers::get_by_name(..)` for the row it just updated | the command result, or the aggregate it loaded |
| `CreateApp` | `Apps::get(..)` for the row it just inserted, including the database-assigned creation timestamp | Keep the read inline until the command can return the same timestamp |
| `CreatePolicy` and `UpdatePolicy` | `Policies::get_by_name(..)` for the stored row and its database-assigned timestamps | Keep the reads inline until the commands can return the same timestamps |
| `RecordApprovalNotification` | `ApprovalNotifications::get(..)` for the first delivery, including on duplicate and racing calls | Keep the projection inline until the command can return the winning delivery |

`ReleaseService::annotate_release` is a decision read of the same rows: it asks which of a project's
triggers match the release being annotated. It keeps working while the projection is inline, and it
is the read that makes the trigger rows worth projecting at all.

### Projections that cannot move to an asynchronous runner yet

A read model whose row no event can rebuild, or whose row no version guards, has to stay inside the
command's transaction until that is fixed:

| Projection | Why |
|---|---|
| `triggers` (`forest-persistence/src/projections/triggers.rs`) | unguarded: the row has no `stream_version`, because adding one is a migration, so a replay would rewrite it forwards and backwards ([Triggers move onto the pipeline](/decisions/forest-legacy-aggregates-on-pipeline.md)) |
| `apps` and `app_tokens` (`forest-persistence/src/projections/apps.rs`) | Both lack a version guard; `TokenCreated` also omits the token hash, which is only available to the inline write ([apps and token credentials](/decisions/forest-legacy-aggregates-on-pipeline.md#apps-and-token-credentials)) |
| `policies` (`forest-persistence/src/projections/policies.rs`) | Unguarded: the row has no `stream_version`, so replay can overwrite it with an older state |
| Components, staging, files and manifests (`forest-persistence/src/projections/components/`) | No stream-version guard. A manifest event does not contain its body, and publication uses the staged shape and the artifact rows in the event transaction. |
| `destinations` (`forest-persistence/src/projections/destinations.rs`) | No stream-version guard. A create projects the submitted sensitive-key list while the event carries the normalised list. Legacy row seeding appends a created event without inserting a second row. |

## What never goes into an event

The event log is append-only and replayed forever. **Secrets, credentials, ciphertext, wrapped keys and customer bodies never go into events.**
- Put them in an ordinary table written in the same transaction, which a delete or rotation overwrites.
- Reference them from the event by metadata only (version, key reference, who, when).
- Example: `org_secret_values` beside the `forest-org-secret` stream ([Org secret store](/decisions/org-secret-store.md)).

Legacy destination metadata is an exception: an old raw value stays in destination event history after it is moved to the secret store. The destination update replaces it with a reference, but this does not rewrite history. See [Destinations refer to org secrets by URI](/decisions/terraform-secret-references.md).

## Deliberate raw-table exceptions

| Table | Why it is not a stream |
|---|---|
| `org_secret_values` | Secret material that must be destroyable |
| `artifact_staging`, `artifacts`, `artifact_files`, `blob_storage` | The existing upload registry and PostgreSQL copy of artifact bodies. The `Artifacts` repository retains separate statements; S3 writes and their compensating deletes stay outside PostgreSQL. |
| `component_artifacts` | Binary upload writes metadata directly after the object PUT; it does not append a component event. |
| `environments` | Existing SQL registry and source of truth for environment CRUD; moving it into the layer crates preserves its statements and transaction boundaries without introducing a stream |
| `organisations`, `organisation_members`, `organisation_allowed_domains` | Existing SQL registry and source of truth for organisation identity, access and allowed domains. `OrganisationDirectory` keeps its statements and transaction boundaries without introducing a stream |
| `org_events` | The existing per-organisation feed and audit log behind durable subscriptions. It is append-only already, and secret use (`resolved`) is audited here rather than growing an aggregate stream per use |
| Lease and claim columns (`event_deliveries.leased_until`) | Ephemeral queue mechanics on a projection; not rebuilt from events |
| `release_jobs.leased_until` and the watchdog's guarded expiry `UPDATE` | A release job's lease, moved by heartbeats without an event. The expiry marks the row before the `Interrupted` event is projected, in the same transaction. A rebuild derives the lease from the claim time, so rebuild only with no job claimed |
| `forest_outbox` | Facts staged in a plain SQLx transaction on their way to a mire stream, deleted once mire has them ([shared outbox](/decisions/transactional-outbox.md)). It is never a source of truth: a row that is gone is on its stream |
| `release_states` / `release_events`, `terraform_plans`, sessions and tokens | Pre-mire stores. They are debt, to move stream by stream; don't extend them with new state |

## PostgreSQL rules

- **Migrations** are forward-only and timestamp-named. Never edit one that has shipped to a shared environment. Each new file starts with a comment saying why the table exists.
- **Schema.** `CHECK` constraints instead of enum types, and `clock_timestamp()` for defaults. Index names follow `<table>_<purpose>_idx`. The organisation leads tenant-scoped keys and indexes.
- **Tenancy.** Every tenant query filters by organisation, and authorization happens before the query (`grpc/authorize.rs`).
- **Idempotency.** Use deterministic stream ids, already-satisfied commands, and unique keys with `ON CONFLICT DO NOTHING`.
- **Queues.** `FOR UPDATE SKIP LOCKED` claims, a lease the outcome write must still hold, and attempts counted at claim time.
- **Transactions** never span a network call.
- **sqlx.** Queries use the compile-time macros. After changing one, run `cargo sqlx prepare -- --all-targets` from the crate, so the `.sqlx` offline cache the Docker build uses stays current. `apps/forest/CLAUDE.md` has the exact steps.
- **Durable versus lossy.** Durable subscriptions over `org_events` are the source of truth for delivery. NATS messages are lossy wake-ups, so every consumer also polls.

## Testing

- Pure aggregate and command tests, including "the second call records nothing".
- Projection tests that apply the same event twice, and an older one after a newer one.
- Acceptance tests against a real Postgres with unique names per test. There is no database cleanup between tests.
- A test that the event log holds no secret material wherever an aggregate sits next to sealed data.

[^mire]: mire event store
