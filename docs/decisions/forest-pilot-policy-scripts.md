---
type: Decision
title: The pilot slice sets the shape for every feature move
description: Policy scripts move into forest-domain, forest-pipeline, forest-persistence, forest-infrastructure, forest-grpc-mapping and forest-features first, and this is the shape every later slice copies - the file map, the pipeline contract (no snapshots, a mire TransactionalEventHandler projection, inline until Phase 3) and the dependency-injection rules.
resource: https://github.com/understory-io/forest/blob/main/apps/forest/crates/forest-server/tests/module_dependencies.rs
tags: [architecture, layout, features, pipeline, pilot]
status: draft
generated: { by: omp/deepseek-v4.1-flash, at: 2026-12-12T17:33:00Z }
---

**One slice moves before twenty-four copy it.** The layer crates exist ([forest-server's layers are Cargo crates](/decisions/forest-server-layered-crates.md)); policy scripts are the first feature through them, because the shape it sets is what every later slice adopts. Kasper, 12 December 2026: "do one feature slice move first, validate that that is good, before moving on and doing them in parallel."

## Decision

Policy scripts — `Publish`, `Retire`, `List`, `Get` — move out of three forest-server files into the layer crates, and every layer has an example to copy:

| File | Holds |
|---|---|
| `forest-domain/src/policies/script/{mod.rs,events.rs,commands.rs,tests.rs}` | the `PolicyScript` aggregate, `PolicyScriptEvent`, `PolicyScriptCommand`, `stream_id`, `is_valid_name`, `MAX_VERSIONS`, the domain tests and the stored-event golden test |
| `forest-domain/src/identity/actor.rs` | `Actor`, moved; `forest-server/src/actor.rs` is now a one-line re-export |
| `forest-pipeline/src/{lib.rs,unit_of_work.rs}` | `CommandPipeline::{record,record_in}`, `Outcome`, `PipelineError`, `handled` |
| `forest-persistence/src/projections/policy_scripts.rs` | `PolicyScriptRows`, whose private `apply(event, stream_id, stream_version, conn)` holds the SQL unchanged and whose `handle` is the mire entry point |
| `forest-persistence/src/repositories/policy_scripts/{mod.rs,records.rs,error.rs}` | the read model (`PolicyScriptsReadModel`, `PolicyScripts`, `PgPolicyScripts`) over its two row types, and, apart from both, the command error `PolicyScriptsError` with its `From` conversions |
| `forest-persistence/src/repositories/{organisations,actor_labels}.rs` | the `organisations` existence check and the actor-label SQL, each one copy |
| `forest-infrastructure/src/runtime/authorize.rs` | `AuthorizePort` and the `Authorizer` wrapper the features hold |
| `forest-infrastructure/src/ports/clock.rs` | `Clock`, real time by default, fixed in a test |
| `forest-grpc-mapping/src/policy_scripts.rs` | `to_proto`, `get_response`, `to_status`, with a golden test per error variant |
| `forest-features/src/commands/{publish,retire}_policy_script/{mod.rs,grpc.rs}`, `queries/{list_policy_scripts,get_policy_script}/{mod.rs,grpc.rs}` | the four use cases |
| `forest-server/src/grpc/policy_scripts.rs` | `PolicyScriptsServer { features: PolicyScriptFeatures }`, one delegating line per RPC, the group built once at the mount in `grpc.rs` |
| `forest-server/src/state/policy_scripts.rs` | `PolicyScriptFeatures` and the `PolicyScriptFeaturesState` trait that builds it from `State`; `state/` joins the composition set the file ratchet allows |
| `forest-server/src/grpc/authorize.rs` | the server's `AuthorizePort`, beside the functions it delegates to: the file ratchet allows no new file under `grpc/` |

### The pipeline contract

* **No snapshots and no outbox.** `record` and `record_in` load the aggregate outside any transaction, let the command decide, and only open a `TransactionScope` when there are events to save: save, project each event at its stream version, commit. No events means `Outcome::Unchanged` and no transaction. A lost race comes back as `PipelineError::Store` holding mire's `ConcurrencyConflict`; it is never retried, which is what the stores do today.
* **`Outcome` carries state.** `Recorded(state_after)` is why `Publish` answers `{version, hash, published}` without reading its own projection back; `Unchanged(state)` is today's `!has_pending` no-op; `Refused(error)` is the domain refusal, with no transaction opened.
* **The projection is a mire `TransactionalEventHandler`.** `record_in` applies the value a `ProjectionRunner` registers in Phase 3, unchanged: `PolicyScriptRows::handle(event, conn)` reads the stream id and version from mire and calls the private `PolicyScriptRows::apply`, whose SQL and version guard are today's. It is never an ad-hoc closure over the transaction.
* **`partition_key` is accepted and ignored.** mire 0.7 has no partitions; the parameter is where mire 1.0's routing key goes.
* **No caller sees a `TransactionScope`.** `forest-pipeline` is the only crate that opens one for a command, and `forest-persistence` is the only crate with SQL in it. A failed write arrives as `PipelineError`, and the store's own error type converts it in one `From` beside itself, so no feature repeats that mapping.
* **`RetirePolicyScript` reads its own projection after writing.** Marked `// read-after-write:` and listed in [Persistence](/architecture/persistence.md)'s read-after-write inventory; it keeps reading that way while the projection runs inline.

### Dependency injection

Only `main.rs` and the `<Type>State` impls touch `State`. `PolicyScriptFeaturesState::policy_script_features` builds the four handlers from the pool, the event store and the clock, the mount in `grpc.rs` calls it once, and the gRPC impl holds the resulting `#[derive(Clone)]` group rather than `State`. Features hold cheap clones of ports and read models; `forest-server/src/state/` joins `cli/` in the composition set the layout test allows.

Identity is decided, not negotiated: the `Actor` lives in the domain because `forest-infrastructure` cannot depend on the server, and the server implements `AuthorizePort` by delegating to `grpc/authorize.rs`. The codes, the messages, the App-token branch and the `require_org_access` order are unchanged. The auth layer still lives in `forest-server`; when it moves into `forest-infrastructure` the port is dropped and every `grpc.rs` call stays as it is.

## Considered

- **Re-export stubs at the old paths.** Rejected: the moved file is gone, and a stub would keep a second name for the same code alive across every slice. `actor.rs` is the one re-export, and the brief asks for it.
- **Leaving the acceptance tests untouched.** Rejected: `policy_scripts.rs` imports two things that moved and applies an event through `PolicyScriptRows` now, and the two sibling tests seeded policies by reaching into the deleted store. They keep every assertion and every name; the seeding goes through the publish feature handler, so the stream and the `published_by` label are what the API writes.
- **Trusting the authorization scan as it was.** A delegating handler no longer names `authorize::`, so the scan accepts a body that is only `self.features.<x>.grpc(request).await`, and a second test walks every feature entry requiring `self.auth.actor(` before `into_inner()` and a `self.auth.require_` call before `.handle(`. All three rules were mutation-checked.
- **An async projection from the start.** Rejected: it changes behaviour, and the capture contract needs the write in the source transaction. Inline today, `ProjectionRunner` in Phase 3, one read model at a time.
- **A command metric in the pipeline.** Rejected for now: it would be a new series, and this slice is behaviour-neutral.
- **Splitting `PolicyScriptCommand` into `Publish` and `Retire` commands.** Deferred: one enum is today's domain, and splitting it is a change to the domain's shape rather than to its behaviour.
- **Updating the accept tests' imports.** Rejected: they are the black-box net for every slice.

## Consequences

- Every later slice has a worked example for the domain, the write path, a read model, a projection, the auth port, the clock, the mapping and a feature folder — and a list of the traps: keep the stream ids, the event names and their serde shape (the golden test), keep the SQL and the transaction boundary, keep the status codes and messages, and put reads the command needs in `forest-persistence`.
- `forest-domain` may now depend on `forest-policy`, the pure Rhai compiler: the Publish command decides whether a script compiles, so that rule stays in the domain, where it already called the same compiler before the move. Cargo's crate table records the edge.
- The ratchets only shrink: the pilot deletes six rows — its three files from `left_to_move`, two from `sql_sites` (`services/policy_scripts.rs` and `grpc/secrets.rs`, whose query moved) and one from `transaction_sites` — and never adds one.
- `forest-persistence` may depend on `forest-pipeline`, for the `From<PipelineError>` conversion it owns. The rest of the edges stand.
- A slice that needs something the pilot did not need (an http entry, a saga, a snapshot) has to say so and go through this record again.

The layers and the checks are in [Layout](/architecture/layout.md); the write path and the projection rules are in [Persistence](/architecture/persistence.md).
