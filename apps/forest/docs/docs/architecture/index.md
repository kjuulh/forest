# Architecture

Explanation for contributors and operators: how Forest is built inside.

## System Overview

```
                    ┌─────────────┐
                    │  forest CLI │
                    └──────┬──────┘
                           │ gRPC
                    ┌──────▼──────┐
                    │forest-server│
                    └──┬───┬───┬──┘
                       │   │   │
              ┌────────┘   │   └────────┐
              ▼            ▼            ▼
         PostgreSQL      NATS     forest-runner(s)
```

## Crates

| Crate | Purpose |
|-------|---------|
| `forest` | User-facing CLI tool |
| `forest-server` | Central backend (gRPC server, scheduler, coordinator) |
| `forest-runner` | Distributed execution agent; registers with the server's `FOREST_RUNNER_TOKEN` |
| `forest-sdk` | Component SDK (traits, protocol) |
| `forest-sdk-codegen` | CUE → Rust/TS code generation |
| `forest-models` | Shared types (users, organisations) |
| `forest-grpc-interface` | Generated protobuf/tonic code |

## Event Sourcing

Forest uses Mire-backed event sourcing for its core domain aggregates:

- **Events** are immutable facts stored in append-only tables
- **Aggregates** reconstruct state by replaying events
- **Projections** are materialized views for fast reads
- **Commands** validate business rules and produce events

Pattern:

```
Command → Aggregate.apply(events) → save_with(events, projection_update)
```

Aggregates: `App`, `Component`, `Destination`, `Trigger`, `Policy`

The component registry reads from the component projection in PostgreSQL. Read
features use the registry read model for catalogue data and file locations, and
the object-store port to fetch files and binaries. Upload and publication use
the component aggregate.

## Release Lifecycle

Releases use a dedicated event store (`release_events` + `release_states` projection):

1. `create_release()` → Queued
2. Scheduler assigns to runner → Assigned
3. Runner executes → Running
4. Runner reports result → Succeeded / Failed
5. ReleaseReaper catches stuck releases → TimedOut

## IntentCoordinator (Saga Orchestrator)

For pipeline releases, the IntentCoordinator manages the multi-stage lifecycle:

- Subscribes to NATS `forest.intent.evaluate` + 5s polling fallback
- Idempotent evaluation: loads full state with `FOR UPDATE SKIP LOCKED`
- Activates stages when dependencies are satisfied
- Handles transitive cancellation
- Tracks `stage_states` JSONB as the saga's source of truth

### Database session timeouts

Every pooled Postgres session starts with these settings. Migrations run on their own connection without them.

| Variable | Postgres setting | Default |
|---|---|---|
| `DATABASE_STATEMENT_TIMEOUT` | `statement_timeout` | `5min` |
| `DATABASE_LOCK_TIMEOUT` | `lock_timeout` | `1min` |
| `DATABASE_IDLE_IN_TRANSACTION_TIMEOUT` | `idle_in_transaction_session_timeout` | `10min` |

Values are Postgres durations (`30s`, `2500ms`, `5min`), and `0` turns a setting off. Any other value stops the server at startup. The settings are sent in the connection's startup `options` parameter, so a pooler in front of Postgres must pass it through. Check with `SHOW statement_timeout` on a pooled connection.

## Scheduler

NATS-driven with 5s fallback sweep:

- Listens for `forest.release.queued` signals
- Picks up Queued releases, assigns to available runners
- Branches on release mode: `"plan"` runs prepare+plan, `"deploy"` runs prepare+release

## Authorization

Every gRPC endpoint enforces authorization:

1. Extract actor from request metadata (JWT / API key / app token)
2. Check org-level access (`require_org_access` / `require_project_access`)
3. Service accounts bypass org checks (cross-org infra access)
4. App tokens are auto-scoped to their organisation

## Event Bus

Organisation-scoped event streaming using the outbox pattern:

- `org_events` table (append-only) with BIGSERIAL sequence
- NATS `forest.events.{organisation}` for wake signals
- gRPC `EventService.Subscribe` for server-streaming to clients; `Subscribe`, `SubscribeDurable` and `AcknowledgeEvents` require membership of the named organisation (an app token: its own organisation)
- Transactional: release state changes write events in the same DB transaction

## Communication

| Channel | Purpose |
|---------|---------|
| gRPC | CLI ↔ Server, Runner ↔ Server |
| NATS | Async signaling (release queued, intent evaluate, event nudge) |
| PostgreSQL | Persistent state, event store, projections |

NATS is used as a signal layer only — all state is in PostgreSQL. If NATS is unavailable, fallback polling (5s intervals) ensures progress.

## Runbooks

- [Mire migration runbook](mire-migration.md) — Replace the old event store with Mire without losing state
