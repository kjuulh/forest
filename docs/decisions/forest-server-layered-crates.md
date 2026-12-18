---
type: Decision
title: forest-server's layers are Cargo crates
description: forest-server takes shiitake's crate-per-layer shape - forest-domain, forest-pipeline, forest-persistence, forest-infrastructure, forest-grpc-mapping and forest-features - so Cargo enforces the dependency direction while conformance tests hold the layout and the old code moves.
resource: https://github.com/understory-io/forest/blob/main/apps/forest/crates/forest-server/tests/module_dependencies.rs
tags: [architecture, layout, crates, conformance]
status: stable
generated: { by: omp/deepseek-v4.1-flash, at: 2026-12-12T15:26:45Z }
---

**The layout is a Cargo graph, not a convention.** forest-server is one crate, so nothing stops a handler from writing SQL, a store from importing tonic, or a domain rule from reading the clock. Kasper, 12 December 2026: "Now that we've done these changes / refactoring to shiitake, we should begin to do the same for forest. I.e. mire, read models, features commands / queries etc."

## Decision

Six library crates under `apps/forest/crates/`, with forest-server shrinking to composition:

| Crate | Holds | May depend on |
|---|---|---|
| `forest-domain` | aggregates (`Aggregate::apply`), events, mire commands, value objects, policies | nothing internal; no `sqlx`, `tokio`, `tonic`, `aws-*` or `async-nats`; no clock |
| `forest-pipeline` | `CommandPipeline::record`/`record_in`, the only command `TransactionScope`, `Outcome` | domain |
| `forest-persistence` | read models as a struct over a trait, one projection per read model, SQL, the migrations folder | domain |
| `forest-infrastructure` | effect ports and their live adapters, the runtime hosts (projection runner, freshness, gRPC auth, telemetry, drain) | domain, pipeline |
| `forest-grpc-mapping` | proto to domain conversions, errors to `Status`, the shared wire helpers | domain, persistence, `forest-grpc-interface` |
| `forest-features` | `commands/<verb_noun>/`, `queries/<get\|list_noun>/`, `sagas/`, each with the `grpc.rs`/`http.rs`/`cron.rs`/`wake.rs` entries it actually has | everything below |
| `forest-server` | `main.rs`, `config/`, `state.rs` + `state/`, the `grpc/` trait impls that delegate, `wiring/`, the tests | all of the above |

Two rules ride on the crates: every read model is a struct over a trait, and every aggregate command write goes through one `CommandPipeline`.

Apps follow the [legacy aggregate write path](/decisions/forest-legacy-aggregates-on-pipeline.md#apps-and-token-credentials). AppService commands use the pipeline, and its queries and the assertion subject lookup share the `Apps` read model.

Existing plain-SQL registries move without introducing an aggregate or a pipeline write. Environments and the organisation directory use cloneable repositories over traits in `forest-persistence/src/repositories/`; command and query features call them directly. The RPC entries keep the original authorization order and status mapping. An existing event emission still runs after the SQL succeeds through the existing event port, not from the repository.

Event subscriptions move the same way: create, update, delete and list become command and query features over the `EventSubscriptions` repository, keeping the reserved-name gate before the organisation-member gate. EventService delegates its four RPCs to features and reuses that repository for durable lookup and acknowledgement. Postgres still serves the event rows; the infrastructure port only wakes the streams. Integration event recording and publication are unchanged.

Notification preferences and listing follow the same plain-SQL path. The `Notifications` repository also serves release-path inserts and the existing server-side `ListenNotifications` stream.

Release health observations follow the plain-SQL path too. Reporting and scheduler seeding share the observation write and its post-write NATS publication. The watch feature subscribes to those same live updates.

ArtifactService delegates all five RPCs to features. `Artifacts` owns staging and file SQL; the artifact object port uses the S3 client in infrastructure. Release annotation and execution share the same artifact file reader as the RPCs.

Destination values and the secret-reference grammar belong to `forest-domain` so read models can use them without importing protobuf. `forest-models` re-exports the values; its wire helpers reuse the same metadata redaction as the domain values.

DestinationService delegates all seven RPCs to features. `Destinations` also serves release-path lookups, and `DestinationRows` writes in the destination event transaction. Legacy row seeding is still a separate append without a projection write. The release selector, executors and secret store remain in forest-server.

RegistryService delegates its catalogue and download RPCs to queries over `RegistryReads`. Upload and publication delegate to commands: the component aggregate writes through the pipeline, and `RegistryWrites` owns the staging, post-commit lookups and direct binary metadata write. File and binary PUTs still precede their database writes; CUE OCI publication still follows commit.

Organisation rule sets reuse the existing SQL store and preset reconciliation rather than changing the write path. Their RPCs share release-stage wire mapping with project pipelines and use the same approver-membership repository as project policies and pipelines.

Project policy CRUD uses the existing aggregate and inline projection through the pipeline. Its list and write responses share the policy read model; evaluation and external release approvals stay on the release path.

Release pipeline CRUD becomes four features over the existing release-pipelines repository behind a trait. The release path reads that same repository for `for_release`; the four RPCs keep their authorization order, stage mapping and approver check.

`SignalService` delegates `report_signal` and `list_signals` to features over a new `ReleaseSignals` repository. The RPC and the release path share one `ReportSignal` use case: it writes the row and then fans the signal out through an infrastructure NATS notify port, and the intent-access checks ride the `Authorizer`. The coordinator keeps its gate check and reads the same repository.

ApprovalService delegates its four RPCs to features. `Approvals` and `ApprovalNotifications` own the read SQL. Recording a Slack delivery uses one pipeline batch for the approval existence check, notification append and inline projection. The release path still owns approval decisions and recipient attribution.

`crates/forest-server/tests/module_dependencies.rs` enforces all of it: the inbound-only crate graph, the feature folder set, the file-level list of `forest-server/src` files still to move, and five source scans (tonic outside its layer, the generated proto types outside the edge, SQL outside persistence, a transaction outside the write path, raw `es_*` SQL anywhere). Each exception list is a `.allow` file beside the test, one site per line, seeded with the sites of the day. A list may only shrink, and that holds by the stale-row check and by review rather than by a frozen copy: a row whose site is gone fails whoever removed the code.

The first change ships the crates, the tests and the docs, and nothing else. Every new crate is empty, so no dead code and no behaviour change ships with it.

## Considered

- **Modules inside forest-server, promoted to crates later.** Rejected: Cargo would not enforce the direction, and a source scan can only approximate the graph it is asked to keep.
- **One large move.** Rejected: a failing accept test could not be attributed to a handler. The pilot is policy scripts alone, validated end to end, then one group per change, each deleting the path it replaced.
- **shiitake's fungus-generated gRPC crate and its `convert.rs`.** Forest keeps `forest-grpc-interface` and its existing buf flow; protos do not change in this work.
- **An async `ProjectionRunner` for every inline projection.** The capture contract needs the notice inside the source transaction, and RPCs such as `RetirePolicyScript` read their own projection straight after writing, so inline projections stay during the layout phase. Moving them is a later, separately approved phase.

## Consequences

- A handler that writes SQL, a service that imports tonic, or a pipeline bypass fails a test instead of a review.
- The ratchets only shrink. Each slice that moves code deletes the exceptions it made obsolete, and the closing slice expects them empty.
- The migration folder and the plain-SQL stores (users, orgs, oauth, pipelines, org rules, environments) keep working as they are; event-sourcing them is a separate phase, one aggregate at a time.
- Behavior is unchanged by design: the same streams, event names, SQL, status codes and transaction boundaries, verified by the accept tests, which this work does not touch.

The layers and the checks are in [Layout](/architecture/layout.md); the write path they route through is in [Persistence](/architecture/persistence.md).
