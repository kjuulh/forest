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

### Native OpenTofu root

Check `forest release prepare --help` for `--native` and `--environment`. Local inspection only. A standalone `forest.cue` declares one project and one pinned `forest/deployment` dependency. Each environment has its own exact destination (`^name$`, lowercase slug) of type `forest/terraform@1`. Its only config is `terraform: {root: ".", include: [...], exclude: [...]}`; both lists default to empty. No component or registry import is needed.

For a shared file, select one environment explicitly, for example `-e data` for `^data-prod$`. Forest checks all routes, rejects duplicate destinations and stages only the selected deployment with its own file rules. It never infers an environment from a ref or the order in CUE. This is not permission to release the selected commit.

For an independent project below this root, set `exclude: ["other/dev"]`. Each entry names a tracked directory containing Terraform configuration, relative to `.` without a trailing slash. The entire subtree, including locks, templates and modules, is omitted; `other/dev-two` is unaffected. Missing, duplicate, overlapping or unsafe directories and includes below excluded paths fail. A child backend is still an error unless excluded. The manifest records `exclude`. Exclude only independent roots: Forest does not evaluate module references. Run backend-free init and validation on the staged tree to catch missing dependencies.

[Native preparation](cli.md#forest-release-prepare) selects committed regular UTF-8 `.tf`, `.tf.json`, `.tofu`, `.tofu.json`, `.tftpl` and `.terraform.lock.hcl` files recursively. A root lock is required. Additional assets must be exact tracked relative paths ending in `.yaml`, `.yml`, `.xml`, `.json`, `.txt`, `.sql`, `.csv`, `.tpl` or `.sh`. Only explicitly included `.sh` files may have the Git execute bit. Forest stages their contents as non-executable text, never runs them, and does not discover paths from `file()` or `templatefile()`.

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
