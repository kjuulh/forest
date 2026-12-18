---
type: Architecture
title: Layout
description: How forest's crates are layered - which crate holds what, which way a dependency may point, where a new feature goes, and the conformance tests that hold the layout while the old code moves.
resource: https://github.com/understory-io/forest/blob/main/apps/forest/crates/forest-server/tests/module_dependencies.rs
tags: [architecture, layout, crates, conformance, forest-server]
status: stable
generated: { by: omp/deepseek-v4.1-flash, at: 2026-12-12T15:26:45Z }
---

**Dependencies point one way, and Cargo says so.** Each layer is its own crate under `apps/forest/crates/`, so an illegal edge is a compile error rather than a review comment. Decided in [forest-server's layers are Cargo crates](/decisions/forest-server-layered-crates.md).

```mermaid
flowchart TB
  server["forest-server: composition"]
  features["forest-features: commands, queries, sagas"]
  mapping["forest-grpc-mapping"]
  infrastructure["forest-infrastructure"]
  persistence["forest-persistence"]
  pipeline["forest-pipeline"]
  domain["forest-domain: rules, no I/O"]
  server --> features
  server --> mapping
  server --> infrastructure
  server --> persistence
  server --> pipeline
  server --> domain
  features --> mapping
  features --> infrastructure
  features --> persistence
  features --> pipeline
  features --> domain
  mapping --> persistence
  mapping --> domain
  infrastructure --> pipeline
  infrastructure --> domain
  persistence --> domain
  persistence --> pipeline
  pipeline --> domain
```

An arrow is a permitted dependency. `forest-grpc-interface` is generated, and it sits outside the order: within the layer crates only `forest-grpc-mapping` and a feature's `grpc.rs` entry may use it, and `forest-infrastructure` may use tonic (the auth layer and the telemetry middleware) but never the generated types. Outside the layer crates, `forest-server` itself, the CLI (`forest`), `forest-models` and `forest-runner` use the generated types by policy, which the crate table in `crates/forest-server/tests/module_dependencies.rs` records. `forest-domain` also depends on `forest-policy`, the pure Rhai compiler: deciding whether a script compiles is a domain rule, and that crate talks to nothing. `forest-persistence` depends on `forest-pipeline` for one `From<PipelineError>` beside a store error, so each feature converts a failed write in one place instead of repeating a match. `forest-release-intents-proto`, the generated ConnectRPC types, follows the same rule by crate policy: `forest-grpc-mapping` and the features may depend on it, `forest-infrastructure` may not. The generated-type scan matches `forest_grpc_interface` only, so for the ConnectRPC crate review keeps the use inside a feature's `connect.rs` entry.

`forest-plan-summary` is a pure leaf shared across the Forest and Forage workspaces. It reduces Terraform plan JSON to value-free counts and bounded, keyed resource identities. It depends on no workspace crate, and its manifest must resolve without the Forest workspace manifest because the Forage image builds it in isolation.

`forest-domain` owns destination values and the secret-reference grammar. `forest-models` re-exports those values for its existing consumers and keeps their protobuf conversions separate from the pure types.

## Where a change goes

| The change | Goes in |
|---|---|
| a rule ("a retired secret can still resolve its old versions") | `forest-domain`, as a pure command and value objects |
| a new endpoint that writes | `forest-features/src/commands/<verb_noun>/{mod.rs,grpc.rs}`, through `CommandPipeline` for aggregates |
| a new endpoint that reads | `forest-features/src/queries/<get\|list_noun>/{mod.rs,grpc.rs}` over a persistence read model |
| a flow that spans aggregates | `forest-features/src/sagas/<noun_phrase>/` |
| a table, a read model, its `apply_*` | `forest-persistence` (SQL lives here and nowhere else) |
| a call to S3, KMS, NATS, ECS, DNS, flux, k8s or forage | `forest-infrastructure/ports` |
| a proto type, a `Status`, an actor label | `forest-grpc-mapping` |
| wiring, config, state, a delegating `grpc/` impl | `forest-server` |

`forest-server` keeps only composition: `main.rs`, `config/`, `state.rs` and `state/` (one `<Type>State` trait per area), `grpc/<service>.rs` files whose methods call `self.x.grpc(request).await`, and `wiring/` for the notmad components. Long-running loops (the coordinator, the scheduler, the reapers, the rotator, the release-job watchdog) become features with a `cron.rs` or `wake.rs` entry; `wiring/` only starts them.

## What the tests refuse

`cargo test -p forest-server --test module_dependencies` and `cargo test -p forest-domain` carry the checks. The first is a test binary of its own, so it needs no database, NATS or MinIO, and the accept-test binary is untouched by it.

Each site list is a file beside it, under `tests/module_dependencies/`: `left_to_move.allow`, `tonic_sites.allow`, `grpc_interface_sites.allow`, `sql_sites.allow`, `transaction_sites.allow`, `es_sql_sites.allow`. One site per line, `#` for comments, paths relative to `apps/forest/crates`. A list may only shrink, and that holds by the stale-row check and by review rather than by a frozen second copy: a row whose site is gone fails whoever removed the code, and every row is a one-line diff in a file whose whole purpose is that list.

| Check | Refuses |
|---|---|
| `workspace_crates_only_depend_inward` | a workspace crate depending on one its policy omits; a crate with no policy at all |
| `features_are_only_commands_queries_and_sagas` | a file or folder in `forest-features/src` that is not one of the three kinds, or a loose file inside a kind |
| `new_code_goes_into_a_layer_crate` | a `.rs` file under `forest-server/src` that is neither composition (`main.rs`, `lib.rs`, `state.rs`, `cli.rs`, `cli/`, `grpc.rs`, `state/`) nor a row of `left_to_move.allow`, and a row whose file is gone |
| `tonic_stays_in_its_layer` | `tonic` outside `forest-infrastructure`, `forest-grpc-mapping`, the server's edge, and a feature's `grpc.rs` |
| `generated_grpc_types_stay_at_the_edge` | `forest_grpc_interface` outside the server's edge, `forest-grpc-mapping` and a feature's `grpc.rs` - including anywhere in `forest-infrastructure` |
| `sql_stays_in_persistence` | `sqlx::query`, `raw_sql` or `QueryBuilder` outside `forest-persistence` |
| `transactions_stay_in_the_write_path` | `TransactionScope`, `begin_transaction` or `.begin()` outside `forest-pipeline` and `forest-persistence` |
| `mire_event_tables_are_never_queried_directly` | SQL on mire's `es_*` tables, from anywhere in the layer crates |
| `the_domain_depends_on_no_io_crate_directly`, `the_domain_source_reads_no_clock` | an I/O crate or a `now()` call in `forest-domain` |

The scans read code lines only: a `//`, `///` or `//!` line is documentation, so a doc comment may name a type or a statement it may not use. Test code is out of scope throughout, deliberately: the accept tests inspect the event store. CI runs no clippy step yet, so these scans are the gate and `forest-domain/clippy.toml` carries the same rules for local runs.

### What the tests cannot see

Text scans, and a ratchet that names files, have edges worth knowing before trusting them:

* `use sqlx::{query}` and then a bare `query!(..)`: the SQL scan looks for `sqlx::query`, `raw_sql` and `QueryBuilder`, so an imported name slips past it.
* A crate-level alias, `pub use forest_grpc_interface as pb;`: the scan flags the re-exporting file and nothing else, so `crate::pb::..` in its siblings is invisible. It is caught where it is written, because no layer crate's `lib.rs` is an allowed file.
* A wrapper in an allowed crate can hand a banned type to a caller the scan never reads: the checks match text, not types.
* Dev-dependency edges: the crate check reads normal and build dependencies, so a layer crate may dev-depend on `forest-server`.
* What a file contains: the ratchet lists files, so a listed file may grow logic until the slice that moves it is reviewed. Nothing but review keeps a listed file from growing.

## A feature slice, by example

Policy scripts are the first feature through the layers, and every later slice copies them. The worked example, file by file and contract by contract, is [The pilot slice sets the shape for every feature move](/decisions/forest-pilot-policy-scripts.md); what matters when reading the code is:

* `forest-domain/src/policies/script/` holds the aggregate, the events and the command. The command takes the time as a value, and the golden test in it pins the stored events' JSON and `event_type`, because old rows have to keep loading.
* `forest-features/src/commands/publish_policy_script/{mod.rs,grpc.rs}` splits the work: `mod.rs` is the handler struct with its ports and an `async handle`, `grpc.rs` is `self.auth.actor(` before `into_inner()`, a `self.auth.require_` call before `.handle(`, and one mapping call. No SQL and no proto conversions in `mod.rs`.
* `forest-persistence` owns the read model (one folder, the command error in its own file beside it), its SQL and the projection: a mire `TransactionalEventHandler` whose private `apply` holds the SQL, so the value `record_in` runs inline today is the value a `ProjectionRunner` registers in Phase 3.
* `forest-server/src/grpc/policy_scripts.rs` is the tonic trait impl, one delegating line per RPC whose whole body is that call, and `forest-server/src/state/policy_scripts.rs` is the `<Type>State` trait whose group the mount in `grpc.rs` builds once.

Environments is the example for moving an existing plain-SQL registry. Its create, update and delete features call the `Environments` repository directly rather than going through `CommandPipeline`; get and list use the same repository. The repository owns the SQL, and the API's existing event emission stays after the successful write.

The organisation features use `OrganisationDirectory` for the registry, membership, visibility, allowed domains and join offers. This is separate from the existing `Organisations::ensure` lookup for other features. The directory owns the join-offer acceptance transaction; DNS verification uses the DNS port outside any transaction. `GetOrganisation` and `SearchOrganisations` require authentication, but neither checks organisation membership. A missing organisation returns `NotFound` on Get; a search with no matches returns an empty page.

AppService builds its eight features once at the mount. The `Apps` read model serves both the app RPCs and the assertion lookup in UsersService. App and token mutations still update their rows in the event transaction; the token hash is a write input, not a replayable event field. See [the legacy write path](/decisions/forest-legacy-aggregates-on-pipeline.md#apps-and-token-credentials).

DestinationService builds seven features at the mount. The `Destinations` read model serves the destination RPCs and release-path lookups, and destination commands use the pipeline with inline rows. Destination executors, release routing and the secret store stay in forest-server and are reached through ports.

OrgRuleSetService delegates its create, update, delete and list RPCs to features built at the mount. The write features reuse `ConfigureOrgRuleSets` for persistence and preset reconciliation; the list feature reads the existing rule-set store. The policy, pipeline and organisation rule-set RPCs share one approver membership lookup. A rule-set mutation still emits its existing organisation event only after the write and reconciliation succeed.

PolicyService builds create, update, delete and list features at the mount. Its evaluation and external approval RPCs still run in forest-server because they belong to the release path.

EventSubscriptionService delegates its create, update, delete and list RPCs to features built at the mount, all reading and writing the `EventSubscriptions` repository. EventService builds its four features at the mount too. Its two streams share the `OrgEventLog` read model and the organisation event wake port, while durable lookup and acknowledgement reuse `EventSubscriptions`. `IntegrationEventReads` serves list requests; the event producers and recorder stay in forest-server.

NotificationService delegates its preference and list RPCs to features built at the mount. `ListenNotifications` keeps its polling loop in forest-server and reads the same `Notifications` repository that release-path producers write to.

ApprovalService builds its four features at the mount. Its read SQL lives in `forest-persistence/src/repositories/`, separate from release-path approval writes. The recording feature uses `CommandBatch` to check the approval and record its notification in the same transaction, including the version-guarded projection.

ReleaseHealthService builds its report, get and watch features at the mount. `ReleaseHealth` owns the observation SQL, including the upsert used by the scheduler to seed pending health. Reports and seeds publish through the same NATS adapter only after the upsert succeeds. Watch follows the live subscription with no observation read or replay.

ReleasePipelineService delegates its create, update, delete and list RPCs to features built at the mount over the existing release-pipelines repository behind a trait. The release path reads that same repository for `for_release`.

ArtifactService builds its upload, commit and read features at the mount. `forest-persistence/src/repositories/artifacts/` owns the staging SQL; `forest-infrastructure/src/ports/` owns the S3 adapter. The artifact RPCs and the release path share a file reader that tries the current object key, then the legacy key, then the PostgreSQL blob.

RegistryService builds its read and write features at the mount. `forest-persistence/src/repositories/registry/` reads the catalogue and resolves download locations. `registry_writes/` owns staging and binary metadata SQL; the commands use `forest-domain/src/components/` and the pipeline for event writes. The object-store and CUE OCI publication effects live in infrastructure.

`SignalService` delegates `report_signal` and `list_signals` to features built at the mount over `forest-persistence/src/repositories/release_signals/`. The RPC and the release path (the generic and flux destination executors) share one `ReportSignal` use case: it writes the row and then fans the signal out through a NATS notify port in `forest-infrastructure`, and the intent-access checks ride the `Authorizer`. The coordinator keeps its gate check and reads the same repository.

## What still has to move

The layout is enforced before the code is in it. `forest-server/src` still holds modules the design maps into the crates, and `left_to_move.allow` names the remaining ones: everything but the composition files, 130 rows of them. The pilot deleted three of them (the policy-script domain, service and projection files), and with them two `sql_sites` rows (`services/policy_scripts.rs` and `grpc/secrets.rs`, whose query moved to `actor_labels.rs`) and one `transaction_sites` row; the trigger slice deleted two more (the trigger domain and its aggregate service) and one `sql_sites` row, while `grpc/triggers.rs` keeps its row as a delegating file under `grpc/`. Every list only ever loses rows. The five scans name the individual files that hold tonic, the generated types, SQL, a transaction or `es_*` SQL. Each change that moves a slice deletes the rows it emptied.
