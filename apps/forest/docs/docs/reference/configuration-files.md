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

After v0.3.25, `release prepare --native` stages all declared environments by default. A multi-environment `manifest.json` lists them in `deployments`. Use `-e data` to inspect just `data`, for example with `^data-prod$`. Older clients require `-e` when more than one environment is declared. Keep the same `forest.cue` on every branch: the hosted release uses the branch matched by the trigger, not the order of the environments in CUE.

For an independent project below this root, set `exclude: ["other/dev"]`. Each entry names a tracked directory containing Terraform configuration, relative to `.` without a trailing slash. The entire subtree, including locks, templates and modules, is omitted; `other/dev-two` is unaffected. Missing, duplicate, overlapping or unsafe directories and includes below excluded paths fail. A child backend is still an error unless excluded. The manifest records `exclude`. Exclude only independent roots: Forest does not evaluate module references. Run backend-free init and validation on the staged tree to catch missing dependencies.

[Native preparation](cli.md#forest-release-prepare) selects committed regular UTF-8 `.tf`, `.tf.json`, `.tofu`, `.tofu.json`, `.tftpl` and `.terraform.lock.hcl` files recursively. A root lock is required. Additional text assets must be exact tracked relative paths ending in `.yaml`, `.yml`, `.xml`, `.json`, `.txt`, `.sql`, `.csv`, `.tpl` or `.sh`. Only explicitly included `.sh` files may have the Git execute bit. Forest stages their contents as non-executable text, never runs them, and does not discover paths from `file()` or `templatefile()`.

After v0.3.24 (`--native-zip` in `forest release annotate --help`), `include` can also name an exact, tracked, non-executable `.zip`. No ZIPs are selected by default. Each is limited to 1–65,536 bytes to bound the encoded upload. The manifest's `size` and `sha256` describe the original bytes. Forest copies the file intact without inspecting, extracting or evaluating its contents. No other binary extensions are accepted.

No globs, symlinks, submodules, imports in overrides or `forest/config.json` collisions. Hidden paths other than locks, recovery tooling, state, plans and tfvars are not inputs. Unexpected Terraform configuration under hidden paths, `secure/` or `restore/` fails preparation rather than being silently dropped. `.terraform/` caches and the specific root recovery files listed under `--adoption` are exceptions. `manifest.json` lists source files with historical imports under `import_files`, never their IDs. File selection does not inspect arbitrary source for embedded secrets.

After v0.3.25 the runner writes the HTTP backend in its working copy. A committed `forest_override.tf` is no longer needed. Keep any unrelated provider constraints. A proposed plan uses a disposable state copy instead. Local inspection accepts no backend, an empty HTTP backend or a legacy `cloud` or `remote` block with a literal organisation and workspace selector. Local backends, configured HTTP backends, duplicate JSON members and `.tofu` files shadowing `.tf` configuration fail. The CLI does not initialize the backend. See [checking an existing root](../guides/lock-terraform-providers.md#check-an-existing-root-locally).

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
setting, GitHub pull requests run as proposed releases.
The root needs a committed `.terraform.lock.hcl`. If the destination has no
state yet, the proposal plans from empty state without creating a backend
state version. The state copy limit is 16 MiB and the plan JSON limit is 64 MiB per
root; larger inputs fail the preview rather than truncating it.

Use this only for private repositories whose same-repository authors you trust
with plan execution. Forks are not eligible. Review changes to the provider
lock before merging them. Use only trusted providers and modules.
`tofu init` fetches registry modules at their pinned versions and Git modules
as usual; private GitHub modules need `forest_github_modules_secret`.
The embedded worker is not a sandbox: a process runs with the worker's OS
identity and network access. The phase split controls the credentials Forest
passes to it, not host isolation.

Only counts and masked OpenTofu text are published. Binary plans and state are
not attached to the proposed release. A step that fails puts its diagnostics in
the Forest log, not in the pull request comment.
A result is refused if Forest observes a
new state version before publishing it. A protected-branch push gets a new
release and uses the ordinary saved-plan workflow, with the selected engine
and provider lock. It cannot apply the proposed plan.

### Plan excerpt on pull requests

Forage shows OpenTofu's own plan text for proposed and saved Terraform plans,
with a summary above it. Long plans fold or link to the full Forest log. The
old `forest_pr_plan_excerpt` setting no longer controls visibility.

After v0.3.25, the PR excerpt uses a diff code block: action markers move to
the start of the line, and `~` is displayed as `!`. In Forest, the release plan
and live logs highlight additions, removals, changes and resource headers
without moving markers or changing the text.

After v0.3.25, Forest uses OpenTofu's `-concise` for plan and apply on OpenTofu
1.7 and newer. OpenTofu 1.10 and newer omit per-resource refresh, read, and
apply progress from PR excerpts and release logs, while still showing the
plan diff, warnings, errors, and summaries. OpenTofu also omits provisioner
output in concise mode. HashiCorp Terraform output is unchanged.

Forest masks exact matches for injected secrets, including private inputs
and provider credentials, plus common base64, JSON-escaped and URL-encoded
forms, before it stores or streams the text. OpenTofu still hides values
marked sensitive. Forest cannot mask secrets it did not inject or arbitrary
transformations of a secret. Resource addresses, unmarked values and other
output can be visible to anyone who can read the repository.

### GitHub App source for Terraform

After v0.3.25, on a Forest and Forage deployment with signed-source support, a
`forest/terraform@1` destination opts in with the string-valued metadata key
`forest_github_source`. Its value is a JSON object:

| Field | Value |
|---|---|
| `project` | Forest project name in the connected organisation |
| `repository` | GitHub `owner/name` |
| `repository_id` | Positive GitHub repository ID |
| `installation_id` | Optional. If provided, must match the enabled GitHub App installation connected to this organisation |
| `branch` | Exact protected branch name, without `refs/heads/` |
| `exclude` | Optional repository-relative path or directory prefix to omit |

Set `forest_release_project_id` to the UUID of `project`. Removing the source
key disables production for that destination. The connected app delivers `push`
and `pull_request` events and has read access to Contents and Pull requests.

Forage uploads the root and calls the same annotation RPC as `forest release
annotate`. The connected service account supplies `github_pull_request` for a
PR test merge or `github_push` for a branch push, with the repository URL,
target branch, commit and, for a PR, its number. Match those source types with
`use_pipeline: true` triggers for the appropriate environment. Branch, title,
author and message patterns and branch restrictions work as for CI.

The pipeline and stage names are arbitrary. A proposed release prefers a
pipeline that plans the target environment without deploying it. It can also
use the normal pipeline: deploy and destroy stages are skipped. A proposed
plan never waits for approval and cannot be promoted. For a merge, make
deploy depend on plan. A `github_push` ignores the pipeline's auto-approval
flag. A successful plan can auto-approve when it is the only plan stage for
its environment, GitHub confirms the exact commit merged into the target
branch, and all its destinations set `forest_merge_auto_approval` to
`on-merge`. Forage checks recent closed pull requests on the target branch
if the commit association has not appeared yet. Without a verified merge the
plan waits for manual approval. Only service-account releases may run on a
GitHub App destination. For a component destination without `forest_github_source`,
use a [prepared proposal](../guides/ci-cd.md#preview-a-prepared-change) instead.

Reopening or editing an open pull request, or marking it ready for review,
starts a fresh proposal for its current head even if the commit has not changed.
Redelivery of the same event resumes the existing proposal. If GitHub times out
while the tree is being packaged, check the project's releases before requesting
redelivery.

The package reads the complete tracked deployment tree from the verified commit,
including ordinary support files and binary assets. Existing `includes` settings
are ignored. The optional `exclude` still omits an independent subtree.
Hidden paths (except the provider lock), state, plans, credentials and reserved
deployment metadata are not packaged from source. Symlinks and submodules at
eligible source paths fail the package. The producer does not run repository
scripts or evaluate `forest.cue`. The hard limits are 512 files, 4 MiB of raw
source in total, 256 KiB per non-ZIP file and 64 KiB per ZIP, to bound GitHub
reads and artifact transport. Upgrade Forest before enabling a producer that
sends binary assets. ZIP paths retain the existing lower-case environment and
destination naming constraint. A push that is no longer the protected tip is
not backfilled.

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

After v0.3.25, the embedded runner plans with up to 64 concurrent resource
operations (`-parallelism=64`), including GitHub previews. Apply still uses
the engine default (10) unless a destination sets `tf_parallelism` to a
positive integer (maximum 4,294,967,295), which overrides both plan and apply.
On older servers, leaving the field empty uses the engine default for both.
The release log reports elapsed milliseconds for source staging, init, and
plan (including refresh), even when Terraform output is withheld for private
inputs. Saved plans also report the time to read, render, and persist the plan.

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
and safe activation. This mount contains no providers, state, plans or Git
credentials.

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
