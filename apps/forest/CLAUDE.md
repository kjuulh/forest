# Forest Development Guidelines

A change to CLI, server or manifest behaviour updates the `forest` skill (`apps/forest/plugin/skills/forest/`) and the docs in the same change; see "Keep the skill current" in the root `AGENTS.md`.

## Layout

New code goes into one of the layer crates under `crates/`, never into `forest-server/src`: the rules into `forest-domain` (pure, no I/O, no clock), the one write path into `forest-pipeline`, read models and SQL into `forest-persistence`, effect ports and runtime hosts into `forest-infrastructure`, proto and `Status` conversions into `forest-grpc-mapping`, and every command, query and saga into `forest-features` (`commands/`, `queries/`, `sagas/`, each with the `grpc.rs`/`http.rs`/`cron.rs`/`wake.rs` entries it actually has). `forest-server` keeps composition only.

The layers, the permitted dependency direction and the conformance tests that enforce them are in [`docs/architecture/layout.md`](../../docs/architecture/layout.md). `cargo test -p forest-server --test module_dependencies` and `cargo test -p forest-domain` are the gate; a new violation fails them, and each exception list may only shrink.

Policy scripts are the first slice through the layers, and they are the example to copy: `crates/forest-features/src/commands/publish_policy_script/` (handler plus `grpc.rs`), `crates/forest-persistence/src/{repositories,projections}/policy_scripts.rs`, `crates/forest-domain/src/policies/script/`, `crates/forest-server/src/{state/policy_scripts.rs,grpc/policy_scripts.rs}`. The contracts to keep — the pipeline never snapshots, a projection is a mire `TransactionalEventHandler`, only `main.rs` and the `state/` traits touch `State`, and a projection read straight after a write is marked `// read-after-write:` and listed in the inventory — are in [`docs/decisions/forest-pilot-policy-scripts.md`](../../docs/decisions/forest-pilot-policy-scripts.md).

Legacy aggregates come next, and triggers is the first of them: the same layers, plus the mapping from the old `save_with` write path to `CommandPipeline::record_in` - the projection is written per event instead of per command, a read straight after a write is marked `// read-after-write:` and listed in the inventory, and a side effect a handler used to run lives behind a port in `forest-infrastructure/src/ports/`. The contracts are in [`docs/decisions/forest-legacy-aggregates-on-pipeline.md`](../../docs/decisions/forest-legacy-aggregates-on-pipeline.md).

## Authorization

Every new gRPC endpoint MUST include authorization checks using `crate::grpc::authorize`. Before any business logic:

1. Call `authorize::extract_actor(&request)?` BEFORE `request.into_inner()`
2. Call the appropriate access check:
   - `authorize::require_org_access(db, actor, org_name, OrgRole::Member)` — for requests with `organisation: String`
   - `authorize::require_project_access(db, actor, project, OrgRole::Member)` — for requests with `project: Project { organisation, project }`
   - `authorize::require_org_access_by_id(db, actor, org_id, OrgRole::Member)` — for requests with `organisation_id: UUID`
3. For requests that only have a resource ID (e.g. `app_id`, `destination name`), look up the owning organisation first, then check access.

Use `OrgRole::Admin` for destructive org-level operations (member management). Use `OrgRole::Member` for everything else.

Service accounts bypass org checks (cross-org infra access). App tokens are auto-scoped to their organisation.

The authz acceptance tests in `tests/accepttest/authz_flow.rs` verify cross-org isolation. Add new tests when adding new resource types.

## Testing

- Tests use the dev database (`DATABASE_URL` from `.env`). There is no `clean_database` — tests must use unique names (UUID suffixes) to avoid collisions across runs.
- Never reset or wipe the database in tests.
- Run `cargo test -p forest-server` to execute all unit + acceptance tests.
- Run acceptance tests 3x to verify idempotency if you change test fixtures.

## Event-Sourced Aggregates

Most of the tree is served by aggregates that predate the layer split, and the two shapes below describe that code; new code follows [Layout](#layout) above and does not land in `crates/forest-server/src`.

The persistence rules, the allowed raw-table exceptions and the write path are in [`docs/architecture/persistence.md`](../../docs/architecture/persistence.md).

- The older aggregates keep their events, state and commands in `crates/forest-server/src/domains/<name>.rs`, their orchestration in `services/<name>_aggregate.rs`, and write with `save_with()` for one event plus projection update. Reads query the projections directly, and projection tables stay as they are.
- `secrets.rs` and `services/integration_events.rs` are the first that write with `mire::Command` and one `TransactionScope` per write. That is the shape `forest-domain` and `forest-pipeline` are named after: the rules as pure commands, and one write path.

A new aggregate therefore puts its rules in `forest-domain`, its write through `forest-pipeline` (from the pilot on), its read model and projection in `forest-persistence`, and its handler in `forest-features`.

## Build

- `SQLX_OFFLINE=true` for compilation without a live database (uses `.sqlx/` cache)
- After adding/changing SQL queries: `mise run db:prepare`. The offline cache the
  release build reads lives at `crates/forest-server/.sqlx/`, and, since SQL moved,
  at `crates/forest-persistence/.sqlx/` too: run `cargo sqlx prepare -- --all-targets`
  from each crate directory that holds the query. Do **not** use
  `cargo sqlx prepare --workspace` — it writes to the workspace root instead and
  leaves the real cache stale, so the query compiles locally (live `DATABASE_URL`)
  and then fails the Docker build, which sets `SQLX_OFFLINE=true`.
- To check the cache is current without rewriting it, from `crates/forest-server`:
  `cargo sqlx prepare --check -- --all-targets`. The `-- --all-targets` matters:
  without it the prepare only walks the lib and bin and deletes the test
  targets' cached queries, which breaks `SQLX_OFFLINE=true cargo test`.
- After adding/changing migrations: `sqlx migrate run --source crates/forest-server/migrations`
- Proto codegen: `buf generate`
