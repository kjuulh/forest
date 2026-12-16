# Configuration Files

Reference for all file types used by Forest.

## Project Files

### `forest.cue`

The main project configuration file. Located at the project root.

```cue
package my_service

import "forest.sh/forest/sdk@v0"

project: sdk.#ForestProject & {
    name:         "my-service"
    organisation: "my-org"
}

dependencies: sdk.#ForestDependencies & {
    "org/component": version: "0.1"
}

"org": "component": sdk.#ForestComponentUsage & {
    env: { /* per-environment config */ }
    config: { /* shared config */ }
}

commands: sdk.#ForestProjectCommands & {
    dev: ["cargo run"]
}
```

`project.metadata.tags` is a list of strings. A [preset](../concepts/presets.md) selects the project when all of the preset's selector tags match. `UpdateProject` replaces metadata when it is present and keeps it when omitted. After forest-server v0.3.24, validation or materialization failure returns `Internal` with `reconcile org rule sets for project` and leaves the fields and preset resources unchanged. Older servers could commit some changes before returning this error.

### Native OpenTofu root

Check `forest release prepare --help` for `--native` and `--environment`. Local inspection only. A standalone `forest.cue` declares one project and one pinned `forest/deployment` dependency. Each environment has its own exact destination (`^name$`, lowercase slug) of type `forest/terraform@1`. Its only config is `terraform: {root: ".", include: [...], exclude: [...]}`; both lists default to empty. No component or registry import is needed.

For a shared file, select one environment explicitly, for example `-e data` for `^data-prod$`. Forest checks all routes, rejects duplicate destinations and stages only the selected deployment with its own file rules. It never infers an environment from a ref or the order in CUE. This is not permission to release the selected commit.

For an independent project below this root, set `exclude: ["other/dev"]`. Each entry names a tracked directory containing Terraform configuration, relative to `.` without a trailing slash. The entire subtree, including locks, templates and modules, is omitted; `other/dev-two` is unaffected. Missing, duplicate, overlapping or unsafe directories and includes below excluded paths fail. A child backend is still an error unless excluded. The manifest records `exclude`. Exclude only independent roots: Forest does not evaluate module references. Run backend-free init and validation on the staged tree to catch missing dependencies.

[Native preparation](cli.md#forest-release-prepare) selects committed regular UTF-8 `.tf`, `.tf.json`, `.tofu`, `.tofu.json`, `.tftpl` and `.terraform.lock.hcl` files recursively. A root lock is required. Additional text assets must be exact tracked relative paths ending in `.yaml`, `.yml`, `.xml`, `.json`, `.txt`, `.sql`, `.csv`, `.tpl` or `.sh`. Only explicitly included `.sh` files may have the Git execute bit. Forest stages their contents as non-executable text, never runs them, and does not discover paths from `file()` or `templatefile()`.

After v0.3.24 (`--native-zip` in `forest release annotate --help`), `include` can also name an exact, tracked, non-executable `.zip`. No ZIPs are selected by default. Each is limited to 1–65,536 bytes to bound the encoded upload. The manifest's `size` and `sha256` describe the original bytes. Forest copies the file intact without inspecting, extracting or evaluating its contents. No other binary extensions are accepted.

No globs, symlinks, submodules, imports in overrides or `forest/config.json` collisions. Hidden paths other than locks, recovery tooling, state, plans and tfvars are not inputs. Unexpected Terraform configuration under hidden paths, `secure/` or `restore/` fails preparation rather than being silently dropped. `.terraform/` caches and the specific root recovery files listed under `--adoption` are exceptions. `manifest.json` lists source files with historical imports under `import_files`, never their IDs. File selection does not inspect arbitrary source for embedded secrets.

Use a single empty `backend "http" {}`. A migration override may replace an existing `cloud` or `remote` block in HCL with a literal organisation and workspace selector (`name`, `prefix` for remote, or literal `tags` for cloud). Remove connection settings and use an empty HTTP backend rather than carrying them into the bundle. Local backends, configured HTTP backends, duplicate JSON members and `.tofu` files shadowing `.tf` configuration fail. The CLI does not initialize the backend. See [checking an existing root](../guides/lock-terraform-providers.md#check-an-existing-root-locally).

### `forest.lock`

Lock file for resolved binary dependencies and local paths, refreshed by `forest update`. A binary download records its version and digest; since v0.3.17, forest also records a binary already present in the shared cache when the project first resolves it. File/template-only registry components have no version/digest lock. Do not edit manually.

```
# forest.lock — do not edit manually
forest-contrib/kubernetes-service@0.1.2 linux/amd64 sha256:abc123...
forest-contrib/terraform-service@0.1.0 path:../../components/forest-contrib/terraform-service
```

**Format:** One dependency per line:

- Registry: `org/name@version os/arch sha256:hash`
- Path: `org/name@version path:relative/path`

### `cue.mod/module.cue`

CUE module metadata. Required for CUE evaluation.

```cue
module: "forest.sh/my-org/my-service@v0"
language: version: "v0.12.0"
deps: {
    "forest.sh/forest/sdk@v0": v: "0.1.0"
}
```

---

## Component Files

### `forest.cue` (Component)

Component metadata — name, version, build and codegen settings.

```cue
package my_component

import "forest.sh/forest/sdk@v0"

component: sdk.#ForestComponent & {
    name:    "my-component"
    version: "0.1.0"
    upload: { type: "rust", source: "./crates/my-component" }
    codegen: { type: "rust", output: "./crates/my-component/src/" }
}
```

### `forest.component.cue`

Component spec schema, commands, and hooks. This is the component's public API.

```cue
package my_component

import "forest.sh/forest/sdk@v0"

#Spec: sdk.#ForestSpec & { /* schema */ }
#Commands: sdk.#ForestCommands & { /* commands */ }
#Hooks: sdk.#ForestHooks & { /* hooks */ }
```

### `spec.cue` (Optional)

Additional CUE type definitions imported by `forest.component.cue`. Useful for separating large type hierarchies.

---

## Generated Files

### `forestgen.rs` / `forestgen.ts`

Generated SDK code from `forest generate`. Contains typed structs matching the component spec, input/output types for commands, and method routing. Regenerated on each `forest generate` run.

### `.forest/component/meta.json`

Build metadata used by built binary components. `forest run build` and built-binary `forest publish` preflight (including `--dry-run`) can write binary hashes and the cached descriptor here. Prebuilt and external publish paths build their manifests in memory and do not write this file.

---

## Server Configuration

### Protected native releases (unreleased; check server help)

Check `forest-server --help` for `--native-routes`. `FOREST_NATIVE_ROUTES` is a path to an operator-owned, read-only JSON array, not project metadata. Omit it for installations without native routes. A configured file must be readable, nonempty and unambiguous. Mount the same reviewed version on every API and scheduler replica before enabling any protected pipeline. Disable pipelines and drain work before changing enrollment. Do not mix guarded and older replicas.

Each row has these fields:

| Field | Value |
|---|---|
| `organisation`, `project`, `project_id` | Exact Forest names and project UUID |
| `repository`, `git_ref` | Canonical `https://github.com/owner/repo` and protected `refs/heads/branch`. Names use lowercase letters, digits and hyphens. No patterns, tags or PR refs. |
| `environment`, `environment_id` | Environment name and UUID, not the destination |
| `destination`, `destination_id`, `pipeline_id` | Exact Terraform v1 destination name and UUID, plus UUID of the pipeline named like the destination |
| `approved` | Omit to reserve the route but deny releases. Otherwise an object with `artifact_id` (UUID), `commit` (full lowercase Git SHA-1) and `files` (relative path to lowercase SHA-256). |

An operator independent of the submitter must verify the protected ref and commit against the source host, reproduce the selected deployment from that commit, and match the uploaded artifact before admitting it. Do not copy identity or hashes from a submitted annotation. Build `files` from the trusted preparation manifest's `files` values (`sha256` only), plus `forest/config.json` from `config_sha256`. Include the provider lock. Do not use recovery overlays. Forest checks the exact deployment inventory against this attestation at admission and dispatch. It does not contact GitHub or follow a moving ref. Revoke stale builds by removing `approved`, not by removing the route.

For an explicitly included ZIP, [annotation](cli.md#forest-release-annotate) and `GetArtifactFiles` use the ordinary deployment path and category. The text content is `forest-native-zip-v1:` followed by lowercase hex, with no separators or newline. This prefix is reserved in native deployments. Check the exact file set, decode the ZIP field and compare its byte length and SHA-256 with the independent manifest. Do not approve the encoded text's hash. Admission, dispatch and worker staging check the original bytes.

Use an explicit pipeline and exactly one environment. The named pipeline must be enabled and the only enabled one targeting that environment. Its stages are `plan-DESTINATION` (manual approval, no destroy) then `deploy-DESTINATION` depending on that plan, both in the selected environment. The artifact declares just that exact destination. Triggers, direct targets and force are denied. A changed binding or missing receipt stops dispatch, including retries. Both executors verify the bytes they consume against that receipt before staging or streaming files. Existing branch policies and release permissions still apply. This is not a PR preview or the [terminal no-promotion policy](https://github.com/understory-io/forest/pull/475).

### `.env`

Local development environment variables:

```env
DATABASE_URL=postgresql://devuser:devpassword@localhost:5432/dev
NATS_URL=nats://localhost:4222
FOREST_SERVICE_ACCOUNT_API_KEY=<optional>
FOREST_RUNNER_TOKEN=<optional>
# Organisation secrets (since v0.3.20): set one key provider, or leave both unset to keep the store off.
# FOREST_SECRETS_MASTER_KEY=<openssl rand -base64 32>
# FOREST_SECRETS_KMS_KEY_ID=<KMS key ARN or alias>
# FOREST_SECRETS_DATA_KEY_MAX_AGE_DAYS=90
```

The `FOREST_SECRETS_*` variables configure the [organisation secret store](organisation-secrets.md#server-configuration). For choosing between them and rotating, see [Operate organisation secrets](../guides/operate-organisation-secrets.md).

`FOREST_RUNNER_TOKEN` is the token a remote `forest-runner` must present to register (the runner reads the same variable). A runner receives release tokens and destination credentials for every organisation, so the server refuses every registration while it is unset, and releases run in-process (unless `FOREST_DISABLE_IN_PROCESS=true`, in which case they wait for a runner that cannot register). Give the runner the token through the environment, not `--runner-token`, and use a TLS `FOREST_SERVER_ADDR`: the token travels as a bearer header.

### Restrict a destination to one release project

Set `forest_release_project_id` in destination metadata to a canonical project UUID
from `forest project id -o ORG -p PROJECT`. Omit it for a shared destination.
Forest excludes other projects before matching names, regular expressions or
pipeline environments. Naming a destination explicitly cannot override this.
Dispatch rechecks queued work, including retries, and drift checks use the same
restriction. The key is consumed by Forest, not sent to runners. It does not
grant access, change past releases, move state or replace secret policies.
An engine version binding by itself does **not** scope a destination.

### Proposed Terraform plans

After v0.3.25, on servers that admit the `forest_github_source` destination
setting, GitHub pull requests use their destination's plan-only pipeline.
The root needs a committed `.terraform.lock.hcl` and an existing plaintext
state version in Forest. A protected state binding is not used as a
plaintext fallback. The state copy limit is 16 MiB and the plan JSON limit is
64 MiB per root; larger inputs fail the preview rather than truncating it.

Use this only for private repositories whose same-repository authors you trust
with plan execution. Forks are not eligible. The proposed root must keep the
provider lock from its protected base commit. A changed lock produces a
refused proposal, not permission to install different plugins. Review provider
updates separately before merging them. Use only trusted providers and modules;
module calls must be local HCL or supplied by the approved module mirror.
The embedded worker is not a sandbox: a process runs with the worker's OS
identity and network access. The phase split controls the credentials Forest
passes to it, not host isolation.

Only opaque plan results are published. Raw plans, state and command output
are not attached to the release. A result is refused if Forest observes a
new state version before publishing it. A protected-branch push gets a new
release and uses the ordinary saved-plan workflow, with the selected engine
and provider lock. It cannot apply the proposed plan.

### Plan excerpt on pull requests

After v0.3.25, a `forest/terraform@1` destination with the metadata key
`forest_pr_plan_excerpt` set to `true` keeps the changed resources of a
single-root plan as OpenTofu renders them, for both proposed and ordinary
releases, and Forage shows them on the pull request under **OpenTofu plan**.
Unset, a pull request shows counts only. OpenTofu hides attributes marked
sensitive; anything else in a changed attribute becomes visible to everyone who
can read the repository, so set this only for roots whose plans are safe to
show there. Values Forest resolved for the run are masked as in the release
log. An ordinary release that uses private inputs withholds its raw plan
output, so it keeps counts only. The key is a runner setting and is not passed
to Terraform.

### GitHub App source for Terraform

After v0.3.25, on a Forest and Forage deployment with signed-source support, a
`forest/terraform@1` destination opts in with the string-valued metadata key
`forest_github_source`. Its value is a JSON object:

| Field | Value |
|---|---|
| `project` | Forest project name in the connected organisation |
| `repository` | GitHub `owner/name` |
| `repository_id` | Positive GitHub repository ID |
| `installation_id` | Positive ID of the enabled GitHub App installation connected to this organisation |
| `branch` | Exact protected branch name, without `refs/heads/` |
| `exclude` | Optional repository-relative path or directory prefix to omit |

Set `forest_release_project_id` to the UUID of `project`. Removing the source
key disables production for that destination. The connected app delivers `push`
and `pull_request` events and has read access to Contents and Pull requests.

| Annotation source | Exact pipeline | Stages |
|---|---|---|
| `github_pr_preview` | `<destination>-preview` | `plan-<destination>`, `auto_approve: true`, no deploy |
| `github_native_push` | `<destination>` | `plan-<destination>`, `auto_approve: false`; then `deploy-<destination>` depending on the plan |

Both stages target the destination's environment. Each source needs an enabled
pipeline trigger matching only that source and protected branch, with exactly
that environment, no destination override and no force. Forest checks admission
and routes the annotation; the GitHub producer does not choose a pipeline.
The legacy enrolled preview does not require this metadata.

The package reads the complete tracked deployment tree from the verified commit,
including ordinary support files and binary assets. Existing `includes` settings
are ignored. The optional `exclude` still omits an independent subtree.
Hidden paths (except the provider lock), state, plans, credentials and reserved
deployment metadata are not packaged from source. Symlinks and submodules at
eligible source paths fail the package. The producer does not run repository
scripts or evaluate `forest.cue`. The hard limits are 512 files, 4 MiB of raw
source in total, 256 KiB per non-ZIP file and 64 KiB per ZIP, to bound GitHub
reads and artifact transport. Upgrade Forest before enabling a producer that
sends binary assets. ZIP paths retain the
existing lower-case environment and destination naming constraint. Forage
stops retrying a delivery after ten minutes; a push that is no longer the
protected tip is not backfilled.

#### What a GitHub-produced release records

After v0.3.25, on a Forage build with release metadata, the release also carries
the values below. They describe the release and never decide what is planned or
deployed. Each comes from GitHub's API, read with the App installation, or from
the signature-verified webhook body. A value GitHub does not supply is omitted.

| Recorded as | Protected-branch push | Pull request preview | Source |
|---|---|---|---|
| Title | First line of the commit message, else `Push to <branch>` | `<PR title> (#<n>)`, else `PR #<n>` | GitHub API |
| `ref.commit_message` | Message of the pushed commit | Message of the pull request head commit | GitHub API |
| `ref.version` | `<branch>-<first 7 of the SHA>` | Not set | Signed webhook SHA, verified as the protected tip |
| `context.web` | Commit URL | Pull request URL | Configured repository |
| `context.pr` | URL of the pull request merged as this commit, when there is exactly one | Pull request URL | GitHub API for the number; configured repository for the URL |
| Release author (`source.user`, `source.email`) | Account GitHub linked to the commit, with the commit author's name; without a linked account, the name only | Pull request author; the name only when GitHub links the head commit to the same account | GitHub API, resolved to a Forest user by the linked GitHub account, never by a commit email |
| `forest.commit.author_name`, `_email`, `_login` | Commit author | Head commit author | GitHub API |
| `forest.commit.committer_name`, `_email`, `_login` | Committer | Head commit committer | GitHub API |
| `forest.commit.compare_url` | `<before>...<sha>` from the push, else from the commit's first parent | The pull request's changed files | Signed webhook `before`, else GitHub API |
| `forest.pr.number`, `.title`, `.author`, `.url`, `.branch` | The merged pull request and its source branch | The pull request and its source branch | GitHub API |
| `forest.actor.login` | Account that pushed | Account that triggered the event | Signed webhook `sender` |

The `forest.*` rows are artifact metadata keys. Titles are limited to 200
characters, commit messages to 8 KiB and names, emails, logins and branches to
256 characters; control characters are removed. A commit's name and email are
whatever its author configured in git: only the linked account is GitHub's own
statement. The commit and pull request lookups are optional: a release is
still produced, with less metadata, when GitHub refuses one.

A pipeline trigger that matches these releases with `--title`, `--author` or
`--commit-message` sees the values above, not the earlier fixed
`Push to <branch>` and `PR #<n>` titles.

### Embedded Terraform runner

After v0.3.21, `forest/terraform@1` destination metadata accepts
`forest_opentofu_versions`, a JSON list of exact [engine bindings](../concepts/destinations.md#terraform-engine):

```json
[{"project_id":"7ef13de6-f3fb-4204-a888-243325c05195","environment":"dev","version":"1.13.11"}]
```

`project_id` is the Forest project UUID, not the destination or state ID.
`environment` matches the destination's environment. A matching entry
requires a committed lock even under `warn`. Use a stable `major.minor.patch`
release, not a range, path or URL. Invalid JSON, duplicate matches or a
missing or mismatched release fail the job. Empty, unset or no matching entry
uses the existing `TERRAFORM_EXE` or executable search. This metadata key is
not forwarded to Terraform. HashiCorp Terraform is not in this catalog.

The embedded runner image includes a read-only Linux amd64 catalog at
`/usr/local/share/forest/opentofu/linux_amd64`. Its build reads
`apps/forest/opentofu-linux-amd64.txt` (stable version, zip SHA-256,
executable SHA-256 per line), starting with 1.13.11. On arm64 the build
skips the catalog and jobs selecting a pin fail. The production `tofu`
default remains 1.12.6. An operator-managed read-only mount at that path replaces
the **entire** image catalog. Operators can add versions that way without
a Forest release. Remote runners need their own catalog. Provider caches
are separate.

| Relative path | Content |
|---|---|
| `sha256/<digest>/tofu` | Immutable Linux amd64 executable. The digest is the lowercase SHA-256 of the binary, not the release archive. |
| `versions/<version>` | The 64-character digest, with an optional trailing newline. |

The catalog is populated from signature-verified upstream releases; the
runtime checks the digest. The catalog itself is not signed.
The image builder checks the release checksum signature against OpenTofu
signing key `E3E6E43D84CB852EADB0051D0C0AF313E5FD9F80`, verifies the
archive and compares the extracted executable with the reviewed digest.
External publishers must make the same checks. Publish the immutable binary first, then
atomically publish the version file. Never modify a digest directory or
allow a job to write the mirror. No runner downloads an engine. The
operator's mirror is the trust anchor; Forest checks the binary against it,
not against an upstream signature. A version must be present on every
replica before a project selects it.

### Terraform module mirror

After forest-server v0.3.24, `terraform_module_mirror = "required"` selects
an operator-provisioned module-only mirror for an embedded `forest/terraform@1`
destination. An unset key preserves existing module resolution. Any other
value fails staging. The key is not sent to Terraform and does not grant
access by itself. Older servers ignore the key.

The operator mounts `/usr/local/share/forest/terraform-modules` read-only on
each eligible worker. Only the exact destination UUID directory is used:

| Path relative to `<destination-uuid>/` | Contents |
|---|---|
| `bindings.json` | List of `{project_id, environment, repository, pins}`. Project UUID and environment must match the release. Each matching `owner/repo` appears once. |
| `<owner>/<repo>.git` | Self-contained bare Git repository holding the approved commits. No alternate object stores. |

Git pins are `{tag, subdirectory, commit}` and resolve the exact literal
`git::https://github.com/<owner>/<repo>.git//<subdirectory>?ref=<tag>`.
Registry pins are `{source, version, subdirectory, commit}`. They map an exact
`namespace/name/provider` and exact version to a separately reviewed Git
snapshot; use `.` for the root of that snapshot. `commit` is a full lowercase
Git SHA-1 in the bundle. Moving an upstream tag does not change installed bytes.

With the mirror required, every remote module, including a nested or public
one, needs a pin. Local modules must stay in their package. Only literal HCL
sources are supported; JSON configurations and Terraform test modules are
refused. Missing bindings, missing objects and unapproved sources fail before
`init`, with no module download fallback. Provider installation and the
provider lock policy are separate. Normal planning, proposed planning and saved
apply use the same staged sources. Saved apply refuses added, missing or
changed pins and requires a fresh plan.

The [operator guide](../guides/mirror-terraform-modules.md) covers provisioning
and safe activation. This mount is separate from the native parity worker
overlay. It contains no providers, state, plans or Git credentials.

### Native parity previews

**Rollout prerequisite: verify both startup indexes.** Start one migrator first. Before allowing traffic, check these rows on the writer in the application schema:

```sql
SELECT c.relname, i.indisvalid, i.indisready, pg_get_indexdef(c.oid),
       m.version, m.success
FROM (VALUES ('release_intents_native_intake_idx', 20261216090001),
             ('artifacts_upload_idx', 20261216090002)) AS expected(name, version)
LEFT JOIN pg_class c ON c.oid = to_regclass(expected.name)
LEFT JOIN pg_index i ON i.indexrelid = c.oid
LEFT JOIN _sqlx_migrations m ON m.version = expected.version;
```

Both must be ready, valid and recorded successful. Match the definitions against the migration files: nonunique btree on `release_intents (artifact)` with only the `jsonb_path_exists(stages, '$.*.native_intake')` predicate, and nonunique btree on `artifacts (artifact_id, id)` without a predicate. If startup was interrupted, stop all migrators and check that no build is active in `pg_stat_progress_create_index`. For an **unrecorded** migration only, verify ownership, schema and definition first. Drop its exact matching index with `DROP INDEX CONCURRENTLY` outside a transaction, whether invalid or already valid. If absent, skip the drop. Restart one migrator to rebuild and record the migration; repeat the checks above before proceeding. Stop for a different definition, a failed migration row or a missing/invalid index with a successful migration row. Escalate to the database owner; never edit migration history. Before rolling back to older workers, drain all previews and reconcile every pending cleanup lock.

**Off by default.** Intake is a one-use comparison, not a proposal. Drain work first. On every replica, bind the protected source and exact target in `FOREST_NATIVE_ROUTES`. For intake, add `intake_sha256` to the approved build: the lowercase SHA-256 of the exact **clearance** file, which in turn pins the approval and reader review. A worker with a different clearance refuses the run, even if both files are valid. The only allowed pipeline is a single `plan-<destination>` stage for that environment, with no auto-approval, destroy or dependencies. Require `forest_native_preview=required` on a dedicated `forest/terraform@1` destination. Never enroll on a mixed-version fleet.

A route approval cannot extend the plaintext exception. Only `understory` Data (`data-dev` and `data`), Platform (`dev` and `prod`), Finance (`finance`, from `main`) and Core (`dev` to `core-dev`, `prod` to `core-prod`) on the corresponding `understory-io/infrastructure-*` branches qualify. The state must already belong to that organisation and destination. Never enroll a protected locator or a fleet running mixed storage schemas. The five-route worker overlay is opt-in and does not by itself clear a route. Each reservation remains blocked until its own reviewed artifact, mirror and clearance match.

**Core.** Pin the reviewed roots with `removed` blocks and `destroy = false` for `upstash_redis_database.product_insights_cache`, `upstash_redis_database.software_spend_dashboard` and the four dependent Vercel KV URL/token variables. These six live objects were never imported. They are reported as accepted skips, not no-ops. Do not configure the Upstash provider, a count switch or `-exclude`: refresh the entire managed graph including Algolia. Stop if the snapshot, approved actions or refreshed inventory includes any of the six, even indexed. Never use this path to forget an imported resource.

In account `115578597962` require exactly `forest-iac-core-dev-plan`, `forest-vercel-core-dev-plan`, `forest-algolia-core-dev-plan` and `forest-core-dev-inputs-plan`. The last is one private JSON variable file containing `e2e_test_password`, `linear_api_key`, `linear_webhook_secret`, `hubspot_linear_sync_access_token`, `hubspot_linear_sync_client_secret`, `hubspot_linear_sync_linear_api_key` and `restore_data_dev_gateway_keys` (only `understory_agent_gateway_key` and `api_tracking_data_gateway_key`). Each version requires independent review and only `destination:core-dev`. No Upstash grant.

Core prod (account `189949407637`) uses the corresponding four `core-prod` grants, with the six common private variables and `incident_io_endpoint` instead of `restore_data_dev_gateway_keys`. Platform dev requires `forest-platform-dev-inputs-plan` containing only `linear_agent_oauth_credentials`: the three keys `engineering`, `qa`, `groundskeeper` each have `client_id`, `client_secret`, and `webhook_secret`. Core prod's endpoint and Platform dev's Linear credentials are non-ephemeral. Their temporary variables, state copy, and plan stay in the private worker workspace. Neither raw plan nor values become job output or a remote artifact. Never put these inputs in destination metadata. Creating or updating either destination with its private input key fails before metadata is stored (`native_preview_private_input`). Finance and Platform prod accept only the two AWS and Cloudflare plan grants; Platform dev adds only the named private grant.

**Core vendor exception.** The Vercel plan token can write and reading Algolia keys needs Admin. Each exact Core vendor plan grant requires explicit `write-capable-accepted` evidence for that grant and destination, never a claim of read-only access. The plan process receives `VERCEL_API_TOKEN` and `ALGOLIA_API_KEY` from them and `ALGOLIA_APP_ID` from the exact non-secret metadata. None is a Terraform input. The plan cannot resolve apply grants. Core private inputs, Core vendor prefixes and `forest-platform-dev-inputs-` are reserved against generic resolution. This capability does not itself accept a Core prod vendor credential or authorize an apply.

Forest holds the existing state lock. OpenTofu gets a disposable copy of the exact locked head and **no Forest backend credential**. Only this copy switches from the empty HTTP backend to a local backend. The server checks live authority before init, plan, inspection and publication. Removing the preview marker or disabling the pipeline prevents the next handoff and publication. Lease loss stops the child. No approval, remote assignment, saved plan or retry. A second artifact ID for the same upload does not reset its purpose. A fresh upload still needs independent production approval for this target.

**Cleanup pending.** Only a completed comparison after confirmed workspace deletion and process-group teardown can automatically release the lock, in the same transaction that checks the owner and head and publishes the value-free result. Failure, cancellation, a disconnected worker or an uncertain transaction can leave the lock held. Neither lease expiry nor `forest state unlock` clears it. On `intake_teardown_pending`, keep writers stopped. Confirm that the exact job is terminal and that all descendants and private storage are gone, then verify the head against the original receipt. A human organisation admin can then use [`forest state release-native-preview-lock`](cli.md#forest-state) for that exact intent and lock. Do not retry the job.

On each eligible Linux worker, mount the following operator-controlled files read-only, independent of submitted source:

- `/usr/local/share/forest/previews/<destination-uuid>.json`: exact approval, described below. An absent approval refuses the preview.
- The [engine catalog](#embedded-terraform-runner) and an unpacked, executable provider mirror at `/usr/local/share/forest/providers/<registry>/<publisher>/<provider>/<version>/linux_amd64/`. Use only independently verified publishers and packages. No symlinks, zip archives or writable cache. The approved `.terraform.lock.hcl` names each exact provider address and version and includes the Linux package's `h1:` checksum. OpenTofu checks the package against that lock with `init -lockfile=readonly`. There is no direct registry fallback. A matching checksum does not authenticate a publisher.
- For modules, `/usr/local/share/forest/git-modules/<owner>/<repo>.git`: a self-contained operator mirror. The installer copies approved module files and resolves nested sources before offline init. No Git credential or shared object store reaches the child.

An approval has `organisation`, `project_id`, `destination_id`, `destination`, `environment`, `artifact` (UUID), `git_sha` (full reviewed protected head), `state_id` (canonical existing binding), `state_version` (Forest version, not serial), `state_sha256` (exact bytes), `reader_review_sha256` (digest of the independent provider-permissions review for this account and these secret versions), `account_id`, `engine` (`opentofu-<version> linux_amd64 sha256:<binary digest>`), plus:

- `inputs`: exact string-valued destination metadata after Forest checks and removes `forest_release_project_id`, except `forest_native_preview` and `forest_opentofu_versions`. Include `aws_account_id`. Finance, Platform and Core preview routes require the live owner pin. No ambient profiles, static credentials, role override or secret references.
- `core_public_inputs`: optional, Core-only non-secret Terraform JSON projection (e.g. reviewed restore identifiers, switches and payload revision counters). It is covered by the immutable approval digest. It cannot replace a live metadata key or contain any private variable.
- `files`: path to lowercase SHA-256 for every reviewed file relative to the selected root, including `.terraform.lock.hcl` and `forest/config.json`. A missing, extra or changed file fails admission.
- `modules`: optional list of `{project_id, environment, repository, pins}`. Use `owner/repo` and exact `{tag, commit, subdirectory}` HTTPS Git pins or `{source, version, commit, subdirectory}` registry pins, with full lowercase Git SHA-1s. Pin every remote call including nested sources. Local paths must remain inside the approved package.
- `versions`: exact secret names to current positive integer versions. For destination `D`, `forest-iac-D-plan` holds the JSON pair `access_key_id` and `secret_access_key`. The role is `ForestNative<PascalCaseDestination>Plan` in `account_id`. Optional `forest-cloudflare-D-plan`, `forest-stripe-{es,dk}-D-plan` and `forest-stripe-{es,dk}-ingest-D` supply provider and ephemeral application inputs. Require exactly one literal selector `destination:D`. The `forest-iac-`, `forest-cloudflare-`, `forest-stripe-es-`, `forest-stripe-dk-` and `forest-linear-agents-` prefixes are reserved: generic references and integration resolves are refused, including for writer secrets.
- `managed`: count of distinct managed addresses including no-ops. `inventory_sha256`: lowercase SHA-256 of all those addresses sorted by UTF-8 bytes and joined with LF, no trailing LF. `changes`: exact managed non-no-op address to ordered action array. Outputs must be unchanged except for the exact output-only creates of `tunnel_auth_host` and `tunnel_domain` on the two Platform baselines. Their resource action map must still match exactly. A match never permits an apply.

**Not cleared for production use.** The listed scopes run directly on a normal unprivileged Linux worker with in-process execution, `FOREST_RELEASE_JOBS=on`, Git, `/bin/sh`, `/bin/rm` and sufficient space on the `/dev/shm` tmpfs. Each job gets a new mode `0700` directory there, including its own home, temporary files, state copy, provider data and binary plan. There is no ordinary-disk fallback. Commands inherit neither worker environment nor extra file descriptors. Only `plan` receives provider credentials and input variables. The server removes the private variable files before inspection. Cancellation or expiry stops the job group. A helper watches for worker loss and attempts to remove the directory and kill the group; a crash is not proof of cleanup.

**Trust boundary.** There is no sandbox or namespace requirement. Reviewed code and trusted providers run as the worker's user with its filesystem and network access. Directory permissions and process groups do not isolate other processes with that user ID, stop a program from detaching, or block metadata endpoints. Stronger isolation (for example, bubblewrap if feasible on Fargate, or a separate task per run) is deferred. This exception does not cover other destinations.

**Independent clearance.** The catalog and approval alone are insufficient. Mount two additional immutable files under `/usr/local/share/forest`, each named `<destination-uuid>.json`. Use RFC 3339 times and a maximum 24-hour validity window. The earliest expiry across admission, worker catalog and freshly loaded execution documents governs every command. Expiry stops a running command even if its job lease has been renewed. Never include a key value in either file.

- `reader-reviews/`: an independent review of `organisation`, `project_id`, `destination_id`, `destination`, `environment`, `artifact`, `git_sha`, `versions`, `reviewer`, `reviewed_at`, `expires_at`, `bootstrap_assume_only` (the exact plan role ARN), `role_permissions` (`read-only`) and `vendor_permissions` (each non-AWS grant name mapped to `read-only` except the two Core vendor plan grants above). The exact file digest must equal `reader_review_sha256`.
- `clearances/`: pin `approval_sha256`, `reader_review_sha256`, `versions`, `issued_at` and `expires_at`. Issue after review. Module retrieval is disabled without an exception. The offline installer uses a standing Git mirror and rewrites staged sources, **not** the approved HTTPS acquisition mechanism in #476. To use it requires separate approval of `offline_mirror_exception` with `decision` (`#476`), exact `artifact`, `git_sha`, `reason` and `expires_at`. No such exception is granted by installing this release. Stripe uses private, plan-only variable files instead of secret `TF_VAR_*` values.

The operator, not the runner, checks the protected Git head independently, keeps it frozen, and verifies effective provider permissions and the exact allowed role before attesting. Neither a grant name nor the review digest proves cloud permissions. If a provider cannot operate with approved reader rights, stop. The runner compares the pinned build and annotation, not a live GitHub branch lookup. Drain jobs before replacing the catalog. Rotation or disabling prevents new resolutions and publication; it cannot retract credentials already delivered. Stop the job and revoke upstream for immediate revocation.

### `docker-compose.yaml`

Located at `templates/docker-compose.yaml`. Starts PostgreSQL and NATS for local development:

```bash
mise run local:up    # Start services
mise run local:down  # Stop and clean up
```

---

## Cache Locations

| Path | Contents |
|------|----------|
| `~/.cache/forest/components/bin/<sha256>/<name>` | Content-addressable binary cache |
| `~/.local/share/forest/contexts.json`, `~/.local/share/forest/contexts/<name>/` | Contexts and their stored logins (platform data dir) |
| `~/.config/forest/forest.cue` | Global tool selection |
| `.forest/` | Project-local cache (build metadata) |

The sha256 names a *directory*, and the executable inside it carries the
component's own name. Running a tool therefore execs `…/<sha256>/<name>`, so
the process sees its real name in `argv[0]`/`$0` rather than a hash — which
matters for tools that dispatch on, or print, their own name. Caches written
by older versions store the binary as a plain `…/<sha256>` file and are
converted in place the first time each tool is used; nothing is re-downloaded.

---

## Download Tuning

A large binary is fetched as several byte ranges at once: 8 MiB ranges, up to
four of one binary in flight, each written at its own offset in one tempfile.
The file is hashed in full and checked against the registry's digest before it
is installed; every range after the first is pinned to that digest, so a
binary republished mid-download is refused rather than mixed. A registry that
predates ranges simply streams the whole binary, as before.

Downloads of several binaries also run concurrently, with bounded, adaptive
concurrency: it starts low, grows while aggregate throughput keeps improving,
and settles at the plateau. Backpressure from the registry (`UNAVAILABLE`,
`RESOURCE_EXHAUSTED`, timeouts) halves it.

| Setting | Default | Meaning |
|---------|---------|---------|
| `--download-concurrency <N>` | adaptive, ceiling 8 | Upper bound on download streams in flight — binaries and the ranges of one binary count against the same ceiling. |
| `FOREST_DOWNLOAD_CONCURRENCY` | — | Same, as an environment variable. |

`1` turns concurrency off entirely: one stream at a time, however many
binaries or ranges — the escape hatch if a registry or proxy misbehaves under
parallel streams. Values above 32 are clamped to 32.

Every gRPC client in the CLI shares one HTTP/2 connection with a 4 MiB
per-stream and 32 MiB connection window. One stream can therefore carry at
most 4 MiB per round trip, so ranges in parallel help when that window is the
limit, on a long link. On a short one a single binary is limited by the
connection instead, and ranges neither help nor hurt: from a 30 ms link, one
31 MB download moved ~47 MB/s whether it ran as one stream or four ranges.

---

## Templates

Component templates live in `templates/deployment/{destination_type}/`:

```
templates/
  deployment/
    forest/kubernetes@1/
      deployment.yaml
      service.yaml
    forest/terraform@1/
      main.tf
      variables.tf
    forage/containers@1/
      .gitkeep
```

Templates are rendered during `forest release prepare` with the project's spec values and copied to the working directory.
