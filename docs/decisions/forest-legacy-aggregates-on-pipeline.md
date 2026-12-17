---
type: Decision
title: Triggers move onto the pipeline, and the legacy write path loses its last shape
description: Triggers are the first legacy `save_with` aggregate to move onto forest-pipeline, and this is the mapping every later one (app, component, destination, policy, device_grant) copies - the command takes the id as a value, the projection becomes a per-event mire handler whose SQL is shaped around the events, and the side effects a handler used to run after the write move behind two narrow ports.
resource: https://github.com/understory-io/forest/blob/main/apps/forest/crates/forest-persistence/src/projections/triggers.rs
tags: [architecture, layout, features, pipeline, triggers]
status: draft
generated: { by: omp/deepseek-v4.1-flash, at: 2026-12-15T20:00:00Z }
---

**One aggregate moves before the other five.** The pilot took a `mire::Command` aggregate through the layers; triggers is the smallest aggregate still on `sqlx`-era `EventStoreExt::save_with`, with an inline projection written per command from the aggregate's state rather than per event. Kasper, 12 December 2026: after the pilot, triggers goes serially, "the one `save_with` shape, before fan-out".

## Decision

Triggers — `CreateTrigger`, `UpdateTrigger`, `DeleteTrigger`, `ListTriggers` — move out of three forest-server files into the layer crates, keeping the pilot's shape and answering the two questions the pilot did not have to:

| File | Holds |
|---|---|
| `forest-domain/src/triggers/{mod.rs,events.rs,commands.rs,matching.rs,tests.rs}` | the `TriggerAggregate`, `TriggerEvent`, `TriggerCommand`, `stream_key`, `RESOURCE_TYPE`, the annotation-matching rule, the domain tests, the stored-event golden test and the wording golden test |
| `forest-persistence/src/projections/triggers.rs` | `TriggerRows`, whose private `apply` holds one write per event and whose `handle` is the mire entry point |
| `forest-persistence/src/repositories/triggers/{mod.rs,records.rs,error.rs}` | the read model (`TriggersReadModel`, `Triggers`, `PgTriggers`) over `TriggerRecord`, the command error `TriggersError` with its conversions, and `evaluate`, which the annotation path reads |
| `forest-persistence/src/repositories/projects.rs` | the project-id lookup every entry needs, with its own error type |
| `forest-infrastructure/src/ports/{org_events,org_rule_sets}.rs` | the two side effects a trigger write has: the organisation event log, and the rule sets a project inherits resources from |
| `forest-grpc-mapping/src/triggers.rs` | `to_proto`, the request-to-domain conversion, and `to_status`, with a golden test per error variant |
| `forest-features/src/commands/{create,update,delete}_trigger/{mod.rs,grpc.rs}`, `queries/{list_triggers/{mod.rs,grpc.rs},evaluate_triggers/mod.rs}` | the five use cases |
| `forest-server/src/grpc/triggers.rs` | `TriggersServer { features: TriggerFeatures }`, one delegating line per RPC |
| `forest-server/src/state/triggers.rs` | `TriggerFeatures`, the `TriggerFeaturesState` trait that builds it from `State`, and the two ports' adapters beside it |

### The `save_with` → `pipeline.record_in` mapping

Every later legacy aggregate copies this list; each line is a contract, not a preference.

* **Same stream id and category.** `save_with` addressed the aggregate by the key `{project_id}/{name}` under the category `trigger`; the pipeline is given the same key, so mire derives the same stream id `trigger-{project_id}/{name}`. The projection therefore recovers the project and the name from the stream id for the three events that do not carry them.
* **Same event names and serde.** The variant names, the `#[serde(tag = "type")]` shape and the `event_type` strings (`trigger.created`, …) are unchanged; the golden test in `forest-domain/src/triggers/tests.rs` pins the JSON and the strings.
* **Same transaction boundary.** `save_with` loaded outside the transaction, opened one, saved, then ran `update_projection(scope.tx())`, then committed. `record_in` loads outside the transaction, decides, saves, runs the projection per event at that event's stream version on the same `TransactionScope`, and commits. `Scope::save`, not `EventStoreExt::save_with`, is what the pipeline calls, and no feature or server file opens a transaction.
* **Transaction-start timestamp exception.** Legacy aggregates on the pipeline fold accepted events after `BEGIN`, not before it as with `save_with`; PostgreSQL `now()` can move earlier by the in-memory clone and fold only, without changing append/projection atomicity or adding a clock call.
* **Same expected-version check and conflict.** The scope's optimistic check is mire's, unchanged; a lost race arrives as `PipelineError::Store(ConcurrencyConflict)` and becomes the same `internal` status a store failure always did.
* **Same empty-pending no-op, decided in the same place.** `!root.has_pending()` used to return without opening a transaction; an empty decision is now `Outcome::Unchanged` with no transaction, and the entries treat `Recorded` and `Unchanged` alike. A create always records, so its `Unchanged` arm is unreachable. The order matters and is kept: the legacy `update` only asked whether the stream was active once it had something to do — a toggle that changes the flag, or a configuration field — so an update with nothing to do decides nothing and the store reads the row back under `trigger not found`, which is how an orphan row stayed readable. `an_empty_update_decides_nothing_even_off_a_missing_stream` in the domain tests pins that.
* **Same RPC codes and messages.** See below: a refused command keeps the operation's message. The project lookup is the one exception, and it keeps its own: a missing project answers `not_found("project not found: organisation/project")`, the sentence `release_registry::get_project_id` produced, and a lookup that failed answers `internal("resolve project")` rather than the operation it preceded.
* **Same auth checks, in the same order.** `extract_actor`, then the project, then `require_project_access(.., Member)`; `authz_coverage` holds every entry to it.

### The projection becomes per event, and its SQL changes shape

The old projection was written once per command from the aggregate's state: `create` inserted the request's parameters, `update` wrote every column from `root.state` after the command, and `delete` deleted and refused if it had deleted nothing. The new one is written once per event, from the event:

| Event | Write |
|---|---|
| `Created` | `INSERT` of the event's columns — the same statement the store ran, `enabled` left to its column default of `true` |
| `Updated` | one `UPDATE` per field group the event carries, so a group the event left alone keeps its values |
| `EnabledToggled` | `UPDATE enabled`, `updated_at = now()` |
| `Deleted` | `DELETE`, keeping the `rows_affected != 1` refusal so the transaction rolls back |

**No version column and no migration.** Unlike policy scripts, `triggers` has no `stream_version`, so this handler cannot guard a replay, and the slice does not add one. It is the first row of [Persistence](/architecture/persistence.md)'s read-after-write inventory under "projections that cannot move to an asynchronous runner yet": the two writes it makes are the whole command, and a replay of the stream would rewrite the row from events alone — which is only safe while the projection runs in the command's transaction.

`Updated` is one statement: every column of a group the event carries is replaced as a whole set (a null pattern member clears its column, an empty target array empties it), and a group the event leaves out keeps its columns. The `$n` booleans in the `CASE` guards are what tell "absent" from "set to null"; `COALESCE` cannot, and up to four statements would write `updated_at` four times.

**Row parity holds for rows that are in sync with their streams, and that is a cutover precondition.** The old projection wrote every column from the aggregate's state on every command, so it repaired a column that had drifted from the stream; a partial write leaves it drifted. Nothing else writes these rows — the projection runs inside the command's transaction — so a drifted row means a hand-edited database, and the difference is pinned rather than assumed: `a_column_that_drifted_out_of_band_survives_the_partial_update` in the parity test asserts that the old statement repairs the column and this one does not.

The rest of the evidence is `forest-persistence/tests/trigger_projection_parity.rs`. Its left side is the old store's own decision and its statements, copied into the test, so a dropped event or a changed decision cannot pass both sides; its right side is the real pipeline. Each side writes in its own transaction and the test checks that each row carries the clock of the transaction that wrote it, so a forgotten or spurious `updated_at` fails. The cases cover a create, a two-event update (flag and configuration together), a partial update of each group with distinct non-empty values, a redundant flag, an empty update, a delete with the exactly-one-row refusal, a re-create under a new id, a **dropped event** (which must make the sides differ, or the comparison proves nothing), and the drift difference above.

### The side effects move behind two ports

The old handler did work after the write: it emitted an organisation event, detached the trigger from the rule set that materialised it, or reconciled that project's rule sets. A delegating `grpc.rs` may not do that work itself, and a feature may not hold `State`, so the two services are reached through ports the server implements:

* `OrgEvents` — `services/event_bus.rs` keeps the row, the NATS nudge and its log-and-continue failure behaviour.
* `OrgRuleSets` — `services/org_rules.rs` keeps `detach` and `reconcile_project`.

Both adapters live in `forest-server/src/state/triggers.rs`, beside the `<Type>State` trait that builds the group: the ports go when those services move into a layer crate, and the features' calls stay as they are.

### Dependency injection

Only `main.rs` and the `<Type>State` impls touch `State`. The mount in `grpc.rs` calls `state.trigger_features()` once and the gRPC impl holds the `#[derive(Clone)]` group. `org_rules.rs` — still in the server, still legacy — asks the same group for its three commands and calls `handle_in_project`, because a materialiser already holds the project id: no features call another feature, and each call is still its own transaction. `release.rs` asks for `evaluate` and keeps its own project resolution and its best-effort error handling around it.

Each command offers two entries: `handle(organisation, project, …)`, which resolves the project and is what a gRPC entry calls, and `handle_in_project(project_id, …)`, which is what a caller that already has the id uses. The resolution error is the same `project not found: …` sentence and the same `not_found` status as before.

### Apps and token credentials

Apps use the same load, decide, append and project ordering with byte-identical SQL. Suspend and delete address the app row ID resolved before hydration, not the ID from the stream. `CreateApp` reads the row after commit for the database-assigned timestamp.

`record_in_with` prepares the token projection only after the loaded root accepts a non-empty decision and before opening the transaction. Only the SHA-256 hash reaches the token row write; the credential and its hash are both absent from the event, and plaintext is returned only after commit.

## Considered

* **A `Conflict` status for a lost race**, as policy scripts have. Rejected: the legacy store reported mire's conflict as an internal failure, and this slice changes no status.
* **Proper status codes for a refused command** (`AlreadyExists`, `InvalidArgument`, …). Rejected: today every refusal but a missing project is the operation's own `internal` message (`"create trigger"`), because the handler wrapped the store call in `.context("create trigger")` before `.to_internal_error()`. The typed error keeps the domain's sentence for the log line and the golden test. Fixing the code a client reads would be a wire change, so it is listed under "Found, not fixed" instead.
* **The old SQL kept in the test as a comparison baseline.** Rejected: it is not dead code in the test, it is the thing the new code has to match, and the parity test is the only place the two shapes can be seen together. The ratchet scans `src`, not `tests`.
* **A `stream_version`-guarded projection.** Rejected: it needs a column and a migration, which is a schema change this slice does not make.
* **Reporting a stored pattern that does not compile.** Kept, after review: `matches_trigger` hands back the pattern it stopped on and `regex`'s own reason, and `PgTriggers::evaluate` logs the warning the old store logged — the same field, the same message. `forest-domain` still logs nothing itself, which is what keeps the domain pure, and matching decides exactly as it did: at most one pattern is reported, because the first failure ends the decision.

## Consequences

* The server loses `domains/trigger.rs`, `services/trigger_aggregate.rs` and their rows in `left_to_move.allow` and `sql_sites.allow`; `grpc/triggers.rs` keeps its row because it stays a delegating file under `grpc/`.
* `forest-domain` gains `regex` and the `serde` feature of `uuid`; `forest-persistence`, `forest-infrastructure`, `forest-grpc-mapping` and `forest-features` gain `uuid`, and the last three `anyhow`. Cargo's crate table in `module_dependencies.rs` records the edges.
* A stored pattern that does not compile is still reported, from the store rather than from matching: `forest-domain` returns it and `forest-persistence` logs it. Nothing else about matching changed.
* A refused trigger command still answers `internal("create trigger")`; see "Found, not fixed" in the pull request.

The layers and the checks are in [Layout](/architecture/layout.md); the write path, the projection rules and the read-after-write inventory are in [Persistence](/architecture/persistence.md); the pipeline contract itself is in [The pilot slice sets the shape for every feature move](/decisions/forest-pilot-policy-scripts.md).
