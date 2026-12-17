# CLI Reference

Complete reference for the `forest` command-line tool.

## Global Options

| Option | Description |
|--------|-------------|
| `--version` | Print version |
| `--help` | Print help |

---

## `forest init`

Scaffold a new project or component from a starter template.

```bash
forest init [STARTER] [--dest <PATH>]
```

| Argument | Description |
|----------|-------------|
| `STARTER` | Starter template name (optional, prompts if omitted) |
| `--dest`, `--destination` | Target directory (default: `.`) |

---

## `forest add`

Add a component dependency to the project.

```bash
forest add <COMPONENT> [--path <PATH>]
```

| Argument | Description |
|----------|-------------|
| `COMPONENT` | Component reference: `org/name` or `org/name@version` |
| `--path` | Use a local path instead of registry version |

Without `@version` it writes the highest stable published version. `@version` is written as given and checked only when a command next loads the project. `forest add` writes `forest.cue` (and a `cue.mod/module.cue` entry), not the lock. A binary download records its version/digest in `forest.lock`; since v0.3.17, forest also records an already-cached binary when the project first resolves it. File/template-only registry dependencies have no version/digest lock.

**Examples:**

```bash
forest add forest-contrib/kubernetes-service
forest add forest-contrib/kubernetes-service@0.2.0
forest add forest-contrib/kubernetes-service --path ../local-dev
```

---

## `forest run build`

There is no `forest build`. A component's build runs as `forest run build`, which dispatches to the build component the project depends on (`forest-contrib/build-rust`, `-go` or `-docker`). That build component writes `.forest/component/output/<os>/<arch>/<name>` for the declared platforms; `FOREST_BUILD_TARGETS=linux/amd64,…` narrows them. A `prebuilt` component builds itself and reads the version to stamp from `forest components version`.

---

## `forest generate`

Generate SDK code from the CUE component spec.

```bash
forest generate --output <DIR> [--language <LANG>]
```

| Option | Description |
|--------|-------------|
| `--output` | Output directory for generated code (default: `codegen.output` from `forest.cue`) |
| `--language` | Target language: `rust`, `typescript`, `deno`, `ts` (auto-detected if omitted) |

---

## `forest publish`

Publish the component to the Forest registry.

```bash
forest publish [--dry-run] [--version <v>]
```

Uploads the built binaries (every platform staged under `.forest/component/output/`), the component's files and its manifest to the effective target registry. It prints `→ Publishing <org>/<name> to <context> (<server>)` (or the server override) before upload. Run `forest run build` before it for built types. Prebuilt dryruns print the target only since v0.3.17; on released v0.3.16 check the context and server overrides yourself.

- `--dry-run` builds the publish manifest without uploading and still needs a login or `FOREST_TOKEN`. Built binary preflight can execute `_meta/describe`, copy the binary into the cache and write `.forest/component/meta.json`; a cached descriptor can be reused. Prebuilt/external shapes skip that probe and those writes.
- The version is `--version` > `FOREST_COMPONENT_VERSION` > `forest.component.version`. `forest components version` prints the result.
- Overwrite is refused while a version is published, prereleases included. Admin unpublish permits reuse, so an exact pin controls selection, not lifetime content identity. Existing binary digest locks reject changed replacement bytes; warm cached binaries are not an online revocation check. Ship a new version instead of reusing one.

---

## `forest validate`

Validate project configuration against component specs.

```bash
forest validate
```

Checks that project config matches component schemas and verifies contract coverage (which deployment hooks are fulfilled).

---

## `forest update`

Refresh binary entries in `forest.lock` to the newest published version matching each dependency's `version:` (`"1.2.3"` exact, `"1.2"`, `"1"` or `"latest"`). Stable versions are preferred; a prerelease is picked only when no stable version matches, or when it is named exactly. `forest.cue` is not rewritten. Other commands resolve a range to a matching binary version lock when present, so a locked binary range moves only when you run `forest update`.

Runtime range resolution and dotted prerelease specs in `forest update` arrived in **v0.3.17**. Released v0.3.16 fails to load project dependency ranges during ordinary commands and rejects dotted RC specs in `update`; exact published versions still work for consumption without `update`.

Lock-first selection applies to registry binary lock entries. File/template-only components have no registry version/digest lock, so their ranges resolve again; choose exact versions for reproducible selection and do not infer binary digest protection for component files.

```bash
forest update [COMPONENT]
```

| Argument | Description |
|----------|-------------|
| `COMPONENT` | Specific component to update (`org/name`). If omitted, updates all. |

---

## `forest run`

Run a project or component command.

```bash
forest run <COMMAND> [ARGS...]
```

Commands are dynamically discovered from component definitions. Supports both short and qualified names:

```bash
forest run status               # Short name
forest run my-component:status  # Fully qualified
```

All trailing arguments are passed as `--key value` pairs to the component.

**Special value syntax:**

| Syntax | Description |
|--------|-------------|
| `--key value` | Pass a literal string value |
| `--key @-` | Read value from stdin |
| `--key @/path/to/file` | Read value from a file |
| `--flag` | Boolean flag (no value — sets to `true`) |

**Examples:**

```bash
# Pass a literal value
forest run seal --env dev --key MY_SECRET --value "my-value" --cert cert.pem

# Read value from stdin (useful for multi-line content like credentials)
cat /path/to/creds.txt | forest run seal --env dev --key NATS_CREDS --value @- --cert cert.pem

# Read value from a file
forest run seal --env dev --key NATS_CREDS --value @/path/to/creds.txt --cert cert.pem
```

---

## `forest release`

Manage the release lifecycle.

### `forest release prepare`

Generate deployment manifests by invoking component hooks, or inspect a [native OpenTofu root](configuration-files.md#native-opentofu-root) locally.

```bash
forest release prepare [--set KEY=VALUE ...]
forest release prepare --native FULL_SHA [-e ENV] [--adoption DIRECTORY]
```

| Option | Description |
|--------|-------------|
| `--set` | Override config values. Format: `org/component.key=value`. Repeatable. |
| `--native` | After v0.3.22. Full local Git commit ID, not a branch or tag. Incompatible with `--set`. Prints a new temporary directory containing `forest.cue`, `manifest.json` and `deployment/`. Does not use `.forest/deployment`, invoke hooks, run OpenTofu or upload. |
| `-e`, `--environment` | With `--native` only. Stage just this environment, not a destination. After v0.3.25, omitting it stages all environments; older clients require it for multi-environment roots. Hosted triggers, not the local checkout, select the environment by branch. |
| `--adoption` | With `--native` only. Read a reviewed `forest.cue` and `forest_override.tf` from this directory for a commit without either file. Omit the recovery tool's `restore/testdata/` fixtures and root `restore_backend_override.tf`, `restore_override.tf` and `restore_imports*` configurations. Separate `restore_opentofu_override.tf` and `restore_lifecycle_override.tf` files stay intact. No automatic merging of provider constraints or lifecycle rules. |

Use a full lowercase commit ID in the repository's storage format and a case- and Unicode-normalization-sensitive filesystem for `TMPDIR`. Adoption requires Unix. Use a directory path without symlinks or `..`. Both files must be regular files, not symlinks. Review both independently of the commit.

The local manifest records the commit, adoption mode, project, route, relative root and SHA-256 digests of the CUE file, generated configuration and sorted source files. It is not signed. The temporary directory persists until removed. Preparation does not upload or release the source.

Ordinary `prepare` does not package standalone OpenTofu roots declared with `terraform.root`; it fails if the project has no deployments left to prepare. In a mixed project, `release create` requires an explicit `-e` for an environment without a standalone root and does not support pipelines, destination selection or `--skip-commit`. Other destination types can still use a config key named `terraform.root`.

**Examples:**

```bash
# Pin an image tag from CI
forest release prepare --set kjuulh/service.tag=abc123

# Override multiple values
forest release prepare \
  --set kjuulh/service.tag=abc123 \
  --set kjuulh/service.env_vars.LOG_LEVEL=debug
```

The `--set` flag overrides values in the component's `config` block without modifying `forest.cue`. This is designed for CI pipelines where the image tag is determined at build time.

### `forest release annotate`

Upload artifacts and create a release annotation. Commit SHA and branch are auto-detected from git if not specified.

```bash
forest release annotate [OPTIONS]
```

| Option | Description |
|--------|-------------|
| `--organisation`, `-o` | Organisation name (required) |
| `--project-name` | Project name (required) |
| `--context-title` | Release title (required) |
| `--context-description` | Release description |
| `--context-web` | Web link to the change |
| `--context-pr` | Pull request link, or positive PR number for a proposal |
| `--commit-sha` | Commit SHA (defaults to the checked-out Git HEAD) |
| `--commit-branch` | Branch (defaults to the PR base branch for detected proposals, otherwise the checked-out branch) |
| `--repo-url` | Repository URL (for proposals, defaults to the detected PR base repository or Git's `origin`) |
| `--commit-message` | Commit message |
| `--source-type` | Source type (e.g., `ci`, `manual`, `github_pull_request`); `github_push` is service-account only |
| `--proposal` | After v0.3.25. Annotate the prepared files as `github_pull_request`. A matching trigger can plan but cannot deploy. Cannot be combined with `--source-type`. |
| `--source-username` | Attribute to a specific user |
| `--source-email` | That user's email |
| `--detect` | Detect the author; for proposals, also read the PR number and base repository and branch from the GitHub Actions event when present. Explicit flags win. |
| `--run-url` | Link to CI run |
| `--metadata` | Key-value metadata (repeatable) |
| `--annotation-only` | Record the artifact without evaluating automatic triggers. |
| `--native-zip PATH=SHA256` | After v0.3.24. Requires `--annotation-only`. Repeat once per independently staged native ZIP. `PATH` is the exact path under `.forest/deployment/`, including `ENV/^DESTINATION$/forest/terraform@1/`; `SHA256` is the lowercase digest of the original bytes. Omitted, duplicate, missing, oversized or mismatched ZIP inputs fail. This does not select files from the checkout or from a local preview. See [native file rules](configuration-files.md#native-opentofu-root). |

A proposal needs no PR number. Without one it remains plan-only but Forage
does not publish it to GitHub. See [preview a prepared
change](../guides/ci-cd.md#preview-a-prepared-change).

### `forest release release`

Execute the release to destinations.

```bash
forest release release [SLUG] [OPTIONS]
```

Select an existing artifact by its annotation slug or `--artifact-id <artifact-uuid>`.
Since v0.3.17, `--ref` / `-r` are rejected during argument parsing, before release
side effects; older CLIs accepted but ignored them. A git branch is not an
artifact identity. This also applies to the `forest release` shorthand.

| Option | Description |
|--------|-------------|
| `--organisation`, `-o` | Organisation name |
| `--project`, `-p` | Project name |
| `--environment`, `-e`, `--env` | Target environment |
| `--destination`, `-d` | Specific destination(s) (repeatable) |
| `--artifact-id`, `--id` | Artifact ID |
| `--force` | Cancel queued releases, jump to front |
| `--pipeline` | Use the project's release pipeline |
| `--no-wait` | Don't stream progress |
| `--validate-only` | Validate one `forest/terraform@1` destination synchronously in the handling server worker: backendless `tofu init` and `tofu validate` with the pinned engine and normal provider/network settings, no destination credentials, state, plan, apply or health wait. Refuses `--force`, `--pipeline`, `--no-wait` and `--no-health`; older servers reject the request before creating a release. |

The existing `release release --pipeline` path still selects or prompts for an
environment before dispatch. Pass `-e <env>` for noninteractive use; the pipeline
ignores that environment filter and can include prod. This prompt limitation
does not change `create`'s target-only flag contract below.

### `forest release create`

**Since v0.3.17.** Released v0.3.16 does not have
this routing. Check `forest release create --help`: newer source makes
`--environment` optional. A local build may still report `0.3.16`.

Prepare and annotate, then let the project's triggers decide. **Without a
target, triggers remain enabled and may deploy through the whole pipeline,
including prod.** With `--environment` or `--destination`, it releases directly
instead and skips triggers, unless `--skip-commit` is supplied. With `--pipeline`,
the whole pipeline runs regardless of the target environment.

```bash
forest release create [OPTIONS]
forest release create --environment <ENV> [OPTIONS]
```

| Mode | Triggers | Releases |
|------|----------|----------|
| no `--environment` / `--destination` | evaluated | whatever a matching trigger starts, usually the project's pipeline |
| `--environment` or `--destination` | skipped, so they can't race the direct release | that target |
| either, plus `--skip-commit` | evaluated | whatever a matching trigger starts |

After v0.3.24, the server refuses approval of a proposed pull request release
even if its pipeline has changed. Its plan is not a deployment candidate.

Prefer trigger-to-pipeline release for environment ordering and plan approval.
Inspect triggers, the whole pipeline and policies first. Released v0.3.16
servers lack pipeline branch-restriction checks, and their soak can count plans
or pass with missing source success. Server source since v0.3.17 closes those gaps
([Policies](../concepts/policies.md)); updating only the CLI does not.
Review branch, artifact and dev elapsed time before approving prod.
Anchored trigger filters are not authorization for
an explicit pipeline start. Never route around a denied policy with `-d`.

An annotation's default source type is detected from CI or falls back to `local`.
Whether it releases depends on the actual trigger filters, not the machine
that created it. No matching trigger means `show <slug>` finds no release intent.

On v0.3.16 and older, `create` requires an environment,
skips triggers and `--skip-commit` releases nothing. For a version-independent
pipeline path, use `forest release prepare` then `forest release annotate
--source-type ci`. For an annotation without trigger dispatch, use
`annotate --annotation-only` after prepare; there is no `--no-release`.

| Option | Description |
|--------|-------------|
| `--environment`, `-e`, `--env` | Release to this environment directly |
| `--destination`, `-d` | Release to these destinations directly (repeatable) |
| `--skip-commit` | Annotate for the triggers even when a target is given |
| `--pipeline`, `--force`, `--no-wait`, `--no-health` | Apply to the direct release, so they need `--environment` or `--destination` |
| `--title` | Release title (default: latest git commit subject) |
| `--description` | Release description (default: git commit body) |
| `--organisation`, `-o` | Organisation (auto-detected from `forest.cue`) |
| `--project`, `-p` | Project (auto-detected from `forest.cue`) |
| `--commit-sha` | Commit SHA (auto-detected from HEAD) |
| `--source-type` | Source type the triggers match on (default: detected CI, else `local`) |
| `--set` | Override config values (same as `prepare --set`). Overrides are recorded in annotation metadata. |

**CI example** (after the tested image is pushed under an immutable tag):

```bash
forest release prepare --set kjuulh/service.tag="$IMAGE_TAG"
forest release annotate --source-type ci --detect
```

Do not also pass an environment to the release action: that can race the trigger.

### `forest release show`

List release attempts by slug, or print one attempt's stages, destinations, plan output and deploy logs.

On forest-server after v0.3.25, plan output and logs name Terraform root outputs and show `(value hidden)` in place of [their values](../concepts/destinations.md#terraform-output-values).

```bash
forest release show <slug> [--page-size <N>] [--page-token <TOKEN>]
forest release show <intent-id|intent-prefix> [--organisation <ORG>] [--project <PROJECT>] [--follow]
forest release show <intent-id> --watch [--receipt <TOKEN>]
```

| Target | Lookup |
|--------|--------|
| slug | Every attempt for the artifact, newest first; supplied organisation and project must match. |
| intent UUID | One exact attempt in `--organisation` (prompted for on a terminal if you belong to several). |
| intent prefix | One attempt in `--organisation`, optionally narrowed to `--project`; an ambiguous prefix is refused. Prefixes need at least eight hex digits. |
| none | Choose an attempt on a terminal, or list the 20 most recent attempts without a terminal. |

Slug lists default to 50 attempts. `--page-size` accepts 1–100 with a list, and
`--page-token` continues the same list. With `--follow`, `--logs-only`, or
`--stage`, a slug with several attempts requires a terminal selection or a full
UUID. `--follow` streams the selected attempt; it does not switch attempts.

Use `--watch` with a full UUID to wait for the display to catch up, then print a
snapshot. Pass `--receipt` with the token printed by a write to wait for that
specific change; otherwise watch the latest committed change at the time of the
request. `--watch` does not follow a deploy and cannot be combined with
`--follow`. If the server cannot confirm catch-up, the command exits nonzero.

`forest release cancel <intent> [-r <reason>]` (after v0.3.25) cancels every
destination of a release that is still queued, and a pull request preview's
running plan. A real release that has started is left running; the command
exits 1 if nothing else was cancelled. `reject` only acts on a plan awaiting
approval.

`forest release approve`, `forest release reject` and `forest release cancel` require a full intent
UUID without a terminal. On a terminal you can choose an attempt explicitly.
On an older server, pass `--project` if the attempt is outside the 50 newest
attempts for the organisation.

With a scoped OAuth token, update the server before updating the CLI: older
servers deny the new read method before they can report it as unsupported.

Under `destinations:` each destination appears once, with the result of the stage that ran last
and that stage's name, for example `✗ [prod] dash0 [FAILED] (deploy-prod)`. Earlier stages, such as
the plan, are under `stages:`. `--format json` keeps its schema and each row's `stage_id` and drops
the earlier rows with the rest, so a script that counted a plan row and a deploy row for one
destination now counts one; `--stage <STAGE>` selects that stage's steps before the collapse, which
is how to read the plan row of a destination that has since been deployed.

---

## `forest project`

Manage projects.

### `forest project create`

```bash
forest project create --organisation <ORG> --name <NAME>
```

### `forest project id`

```bash
forest project id --organisation <ORG> --project <PROJECT>
```

Print the immutable project UUID and a newline to stdout. Both names are
required. You must belong to the organisation. This read-only command does not
create a missing project or change the output of `project list`.

Available after v0.3.21; check `forest project id --help`. If the server is too
old to return the UUID, the command exits nonzero without printing an ID.

### `forest project init`

Initialize from `forest.cue`.

```bash
forest project init
```

### `forest project publish`

Publish project configuration.

```bash
forest project publish
```

### `forest project list`

```bash
forest project list --organisation <ORG>
```

### `forest project releases`

Show current release state per destination.

```bash
forest project releases --organisation <ORG> --project <PROJECT> [--include-previews]
```

Pull request previews are left out unless `--include-previews` is passed (CLI
and server after v0.3.25; an older server lists them anyway). In Forage the
project's Releases page shows only real releases too; its **Show pull request
previews** link opens the previews, and each pull request's check and comment
link to its own preview.

After v0.3.25, each release heading shows the intent's short ID, the release
slug, and when the server provides them, `preview`, the pull request number
and the commit:
`Release c895a568 queasily-exalting-ocelot (<created>) · preview · PR #3295 · commit 0123456789ab`.
`forest release show` takes the slug, the full intent UUID, or the short ID
(at least eight hex digits). CLIs before v0.3.22 only take the slug.

### `forest project trigger`

Manage release triggers. Subcommands: `create`, `list`, `update`, `delete`.

### `forest project policy`

Manage deployment policies. Subcommands: `create`, `list`, `update`, `delete`, `evaluate`.

`--type` is `soak_time`, `branch_restriction`, `supersede_pending` or, after v0.3.21, `approval` (alias `external_approval`):

| Flag (approval) | Meaning |
| --- | --- |
| `--target-environment <ENV>` | Required. The environment whose deploys wait for approvals |
| `--required-approvals <N>` | Approvals needed before a deploy proceeds. Default 1 on `create`; required on `update` |
| `--approver <NAME>` | Who is told when a release waits: an organisation member's username or `admins`. Repeatable. It does not limit who may approve; an unknown name is refused |

`update --type approval` replaces the whole config, so pass `--required-approvals` and every `--approver` again; leaving approvers out clears the list. `create` and `list` print `approvers:` when a policy has any.

### `forest project pipeline`

Manage release pipelines. Subcommands: `create`, `list`, `update`, `delete`.

`list` prints each pipeline's stages as `<id>: <type>(...)`. A plan stage reads `plan(<env>[, destroy][, auto][, policies <names> (<mode>)][, approvers <names>])`; `destroy` and `approvers` are printed after v0.3.21, so an older CLI shows a destroy stage as plain `plan(<env>)` and leaves approvers out. Names in a list are joined with `+`.

---

## `forest destination`

Manage deployment destinations.

### `forest destination create`

```bash
forest destination create --organisation <ORG> --name <NAME> --environment <ENV> --type <TYPE>
```

### `forest destination update`

```bash
forest destination update --organisation <ORG> --name <NAME> \
  --metadata "key=value" \
  --sensitive <KEY>
```

| Flag | Meaning |
| --- | --- |
| `--metadata key=value` | Set one metadata key. Repeatable. Keys you do not name are left alone. |
| `--replace-metadata` | Make `--metadata` the destination's *entire* metadata, deleting every key not named. |
| `--sensitive <KEY>` | Replace the destination's sensitive-key set. Repeatable. Omit to leave the set as it is. |
| `--clear-sensitive` | Empty the destination-declared sensitive set. Keys the destination *type* declares sensitive stay hidden regardless. |

Marking a key sensitive withholds its value from `destination list` and from
every API client; the value itself is kept, and deploys still receive it. Read
one back with `forest destination reveal`.

A metadata value `secret://<organisation>/<name>` refers to an organisation
secret and is resolved for each release (since v0.3.20); since v0.3.21,
`secret://<organisation>/<name>#<key>` picks one field of a JSON secret, and
`create`/`update` print a `warning:` for a raw value under a key named like a
credential. It is only a name, so
it is shown even under a sensitive key. See
[Organisation Secrets reference](organisation-secrets.md#secret-references).

### `forest destination reveal`

Print one withheld metadata value. Deliberately per-key — there is no call that
returns every credential on a destination at once.

```bash
forest destination reveal --organisation <ORG> --name <NAME> --key <KEY>
```

### `forest destination metadata move-to-secret`

Since v0.3.20, org Admin. Moves one stored metadata value into an organisation
secret on the server and replaces it with `secret://<ORG>/<SECRET>`. The value
never reaches the CLI; the old value stays in the destination's history, so
rotate the credential afterwards.

```bash
forest destination metadata move-to-secret --organisation <ORG> --name <NAME> --key <KEY> --secret <SECRET> [--overwrite]
```

Refused when `<SECRET>` already exists, so a live secret is never replaced by
accident; `--overwrite` replaces it.

Prints the reference on stdout. `--destination` is an alias of `--name`.

### `forest destination delete`

```bash
forest destination delete --organisation <ORG> --name <NAME>
```

### `forest destination list`

```bash
forest destination list --organisation <ORG>
```

### `forest destination types`

List available destination types.

```bash
forest destination types
```

---

## `forest state`

For an organisation admin. All commands take `-e/--environment`. The
organisation (`-o`) and project (`-p`) default to `forest.cue`. Specify
`-d/--destination` when several Terraform destinations share an environment.
`list`, `pull`, `versions` and `unlock` use the Forest API; only the exported
backend settings require access to the private state host.

### `forest state env`

Prints shell-quoted `TF_HTTP_*` exports to stdout and the granted access,
state ID and expiry to stderr. `--ttl` accepts seconds or a duration such
as `30m` or `2h` (default `1h`, capped at `12h`). Each credential covers
one state. Anyone who can reach the backend and copy the password can
reuse it until it expires, even after you sign out.

| Option | Backend permissions |
|---|---|
| Neither | Read only; cannot lock or unlock. |
| `--plan` | Read and lock; unlock only with the same credential and lock ID. No state writes or breaking another lock. |
| `--write` | Read, write, lock and unlock by ID, including another holder's lock. Required for `import` and `state rm/mv`. |

`--plan` and `--write` are mutually exclusive. `--plan` needs both CLI and
server after v0.3.21. Check `forest state env --help`. Against older servers
the CLI fails before printing exports; it never falls back to `--write`.

Example for a trusted root with `backend "http" {}`, a personal Forest
login (`forest auth login`), the intended context (`forest context active`),
private network access and separate read-only provider credentials:

```bash
(
  set +x
  exports=$(forest state env -e dev --plan --ttl 30m) || exit 1
  eval "$exports" || exit 1
  unset exports
  tofu init -reconfigure && tofu plan
)
```

The subshell keeps the exports out of the parent shell. Check the context,
project and destination first; never print the exports or pass the password
as `-backend-config`. Use a fresh working directory when switching states.
Provider permissions are independent: **do not run apply with `--plan`**.
Provider changes could succeed before the backend refuses to save state.

The HTTP backend accepts state documents up to 16 MiB. A larger write
returns HTTP 413 without changing the stored version. Use a current CLI
for `forest state pull` and `forest state list` on large states: older
clients cannot decode responses larger than 4 MiB.

Each issuance owns its own plan locks. Expiry or a disconnected laptop can
leave a lock behind; a new credential cannot remove it. `forest state versions`
identifies the holder. `forest state unlock` is a separate admin operation:
only use it after confirming the holder has stopped.

---

## `forest secret`

Since v0.3.20. Organisation secrets: write-only values that destinations and
integrations refer to by name. Alias `forest secrets`. Each subcommand takes
`-o/--organisation`, prompting when omitted.

| Command | Meaning |
| --- | --- |
| `forest secret set <NAME> [--from-file <PATH>]` | Create or replace (org Admin). The value comes from stdin or the file, never an argument; a terminal on stdin is refused; one trailing newline is dropped. |
| `forest secret list` | Name, version, last update, who, and the `secret://` reference; since v0.3.21 also description, rotation, use policy and the destinations that use it. Honours `--format`. |
| `forest secret show <NAME>` | One secret, as `list` shows it. Since v0.3.21. |
| `forest secret update <NAME> [--description <TEXT>] [--rotate-after-days <N>]` | Change settings, not the value (org Admin). Since v0.3.21. |
| `forest secret policy <NAME> [--allow <SELECTOR>]... [--allow-any]` | Show, replace or clear who may use the secret (org Admin to change). Since v0.3.21. |
| `forest secret versions <NAME>` | Versions, who set each, which are disabled. Since v0.3.21. |
| `forest secret disable-version <NAME> <VERSION>` | Emergency revoke of one version, permanent (org Admin). Since v0.3.21. |
| `forest secret delete <NAME>` | Delete (org Admin). Destinations referring to it fail their next release. |

Since v0.3.21, `forest secret set` also takes `--description`, `--rotate-after-days`
and `--allow`, applied together with the value.

```bash
printf '%s' "$TOKEN" | forest secret set forest-runs-token -o acme
```

Details: [Organisation Secrets reference](organisation-secrets.md#cli).

---

## `forest policy`

After v0.3.21 (detect: `forest --help` lists `policy`). Release-decision
policies: Rhai scripts stored per organisation. Nothing evaluates them against
releases yet. Not the guardrails of `forest project policy`. Alias
`forest policies`. The server commands take `-o/--organisation`, prompting when
omitted.

| Command | Meaning |
| --- | --- |
| `forest policy publish --name <NAME> --file <PATH>` | Compile and store as the next version (org Admin). Identical content publishes nothing. |
| `forest policy list` | Latest version, status, who published, and sha256 of each policy. Honours `--format`. |
| `forest policy show --name <NAME> [--version <N>]` | One version's script on stdout, its metadata on stderr; `--format json` prints both as one object. |
| `forest policy retire --name <NAME>` | Mark retired (org Admin). Versions stay readable. |
| `forest policy test <SCRIPT> --fixtures <DIR>` | Run the script against each `*.json` fixture locally, never contacting a server. Exits non-zero when a fixture fails. |

Details: [Release Decision Policies reference](release-decision-policies.md).

---

## `forest environment`

Manage environments.

### `forest environment create`

```bash
forest environment create --organisation <ORG> --name <NAME>
```

### `forest environment list`

```bash
forest environment list --organisation <ORG>
```

### `forest environment get`

```bash
forest environment get --organisation <ORG> --name <NAME>
```

### `forest environment update`

```bash
forest environment update --organisation <ORG> --name <NAME>
```

### `forest environment delete`

```bash
forest environment delete --organisation <ORG> --name <NAME>
```

---

## `forest organisation`

Manage organisations and members.

```bash
forest organisation list
forest organisation members --organisation <ORG>
```

---

## `forest components`

Browse and manage components in the registry.

### `forest components init`

Scaffold a new component from a template.

```bash
forest components init <NAME> [--organisation <ORG>] [--language <LANG>] [--output <DIR>]
```

| Option | Default | Description |
|--------|---------|-------------|
| `NAME` | | Component name (required) |
| `--organisation` | `forest-contrib` | Organisation namespace |
| `--language` | `rust` | Implementation language |
| `--output` | `.` | Output directory |

### `forest components list`

Search and list components in the registry.

```bash
forest components list
```

---

## `forest auth`

Authentication commands.

```bash
forest auth register    # Create a new account
forest auth login       # Authenticate with the server (interactive picker; web or password)
forest auth logout      # Log out
forest auth status      # Show current auth status
forest auth token       # Manage personal access tokens
forest auth assertion --audience <aud>   # Print a short-lived signed token for one audience
```

### `forest auth login` modes

The interactive picker (TTY default) offers two paths; flags select non-interactively:

| Flag | Behaviour |
|---|---|
| `--web` | Open browser at the active context's forage URL, display a one-time code, poll for approval (RFC 8628 device authorization grant). Default when stdin/stderr is not a TTY. |
| `--password` | Legacy username/email + password flow. MFA challenge in the terminal. Required when piping `FOREST_PASSWORD` from a script. |
| `--username <u>` / `--email <e>` | Imply `--password`. Mutually exclusive with `--web`. |

Configuring where the browser opens (web flow):

1. The context's `web_url` field (`forest context set-web-url <name> <url>`).
2. `FOREST_WEB_URL=…` for a per-invocation override.
3. Convention: `forest.X` → `forage.X`; `localhost:4040` → `localhost:3000`.

---

## `forest notifications`

Listen for and manage notifications.

```bash
forest notifications listen [--organisation <ORG>] [--project <PROJECT>]
```

A user sees notifications for their own releases. An app token sees only its own organisation's notifications, and naming another organisation is refused with `app is not scoped to this organisation`.

---

## `forest shell`

Shell integration for the global-tools shim dir.

```bash
forest shell zsh          # emit integration to source from ~/.zshrc (or: bash, fish)
forest shell install      # put the shim dir on PATH so tools run directly
forest shell uninstall    # remove what `install` wrote
```

Fish sources it from `~/.config/fish/config.fish`:

```fish
forest shell fish | source
```

`install` is an optional convenience that puts forest's global tools on your
`PATH`. It's idempotent and reversible.

### What the emitted block does

`forest shell <shell>` emits three things:

1. The idempotent shim-dir `PATH` prepend.
2. The helper functions (`forest-tmp`, `forest-init`, the deferred loader).
3. A block that sources the **shell-integration aggregate** — every installed
   tool's component-declared integration, concatenated into one cached file
   (`$XDG_CACHE_HOME/forest/global/shell/<shell>.sh`).

Tools declare their own integration with `include.shell.init.<shell>` in the
component manifest; forest captures the output once when the tool is fetched. So
shell startup is a single file read: no process per tool, and no lazy download on
the critical path.

If the aggregate doesn't exist yet (fresh install, cold cache), the block starts a
detached silent warm and arms a prompt hook that sources the aggregate the moment
it appears — the integrations land in the shell you're already in, without ever
having blocked it.

### Turning it off

```bash
export FOREST_NO_SHELL_INTEGRATION=1
```

Nothing is sourced and no warm is started, in all three shells. The rest of your rc
file is untouched and `forest` stays on `PATH`.

Reach for this first if a new shell starts misbehaving, because the block sources
script forest did not write — each tool's own integration, concatenated. Setting it
and opening a new shell tells you in one step whether forest is involved: if the
problem goes away it is ours, and if it doesn't, it isn't. That beats bisecting
your rc file.

### `forest-init` — the escape hatch

For tools forest can't discover: ones that aren't forest components (installed via
cargo, brew, …), or forest tools whose component hasn't declared `include.shell`
yet.

```zsh
eval "$(forest shell zsh)"       # defines forest-init — must come first
forest-init kignore init zsh     # cargo-installed, not a forest component
```

It replaces `eval "$(<tool> <args…>)"` without blocking a cold shell: the tool runs
with `FOREST_GLOBAL_NO_FETCH=1`, so a forest shim reports "not cached yet" (exit
`75`, `EX_TEMPFAIL`) instead of downloading at startup. Skipped integrations are
queued and retried from a `precmd` hook (zsh) / `PROMPT_COMMAND` (bash) /
`fish_prompt` event (fish). Cached tools and non-forest commands take the ordinary
path — one exec, `eval` the output.

---

## `forest self`

```bash
forest self check [--prerelease]        # exit 1 when a newer release exists
forest self update [--prerelease]       # latest stable, or highest including prereleases
forest self update <version>            # exactly that release, older ones included
```

Since v0.3.17 (check: `forest self update --help` lists `--prerelease`):

- Without a version, `update` never replaces a newer binary with an older
  release. `--prerelease` applies to one run; `FOREST_PRERELEASE=1` applies it
  to `update`, `check` and the update notice while it is set. Nothing is saved.
- A version must be SemVer (`v` optional); it is also the way back to stable.
- The archive's `.sha256` record must name and match it, and the new binary's
  `forest --version` must equal the requested version, before it replaces the
  running one.
- `forest --version` prints `(commit <sha>)` for release builds and
  `(local build)` from source.

Cutting a forest prerelease is described in `RELEASING.md` at the repo root.

## `forest global add --prerelease`

Follow one tool's prereleases instead of its stable releases.

```bash
forest global add understory/fungus --prerelease   # highest SemVer, prerelease or stable
forest global update                               # keeps following prereleases for it
forest global add understory/fungus                # back to the latest stable release
forest global run understory/fungus@1.3.0-rc.1 -- --version   # one build, once
```

Behaviour:

- Without `--prerelease`, `add` and `update` never select a prerelease. A tool
  with no stable release yet is refused with the newest prerelease named, rather
  than installed, and `update` never moves an entry onto a prerelease.
- With it, `add` installs the highest version by SemVer precedence:
  `1.3.0-alpha.10` beats `1.3.0-alpha.2`, `1.3.0` beats `1.3.0-rc.2`, and build
  metadata (`1.3.0+build.5`) is not a prerelease. The choice is stored as
  `prerelease: true` on that entry in `~/.config/forest/forest.cue`, so `forest
  global update` and the daily background update follow it. `forest global list`
  shows such a tool as `[prerelease]`.
- Running `add` again without the flag returns the tool to stable and clears the
  opt-in; if the tool has no stable release, the opt-in is left as it was.
  Hand-set `env` overrides on the entry are kept either way; `--as` must be
  passed again.
- The opt-in is per tool. Org catalogue subscriptions stay on stable releases,
  and a per-tool entry shadows the catalogue entry as it always has.
- `FOREST_PRERELEASE=1` in the environment follows prereleases for every tool
  that is not pinned, catalogue tools included, for as long as it is set:
  `add` without the flag, `update` and the background update, and
  `run`/`which`/`warm` resolution. It is not written to `forest.cue`. Unset it
  (or set `0`) and the next `update` returns per-tool entries to stable;
  catalogue tools resolve to stable straight away. Catalogue pins, bans and
  `@<version>` pins still win. A tool with only prereleases is not in the org
  catalogue, so it still has to be added per tool. Put it in `~/.zshenv` (or
  your shell's equivalent), not only `~/.zshrc`, so shims run from scripts and
  the background update see it too.
- `@<version>` is an exact pin, prerelease or not, and `update` holds it. It
  cannot be combined with `--prerelease`, nor can a whole-org `add <org>`.
- `forest global run`/`which` with `<org>/<name>@<version>` runs that build
  without changing the installed selection.
- Overwrite of a currently published version, prerelease included, is refused.
  Ship a new build as a new prerelease number (`1.3.0-rc.2`). Admin unpublish
  permits reuse of the number, so exact pins control selection, not lifetime
  content identity. The lockfile keeps the digest first fetched and refuses
  replacement bytes on a later fetch. A warm cached binary can continue running
  without an online revocation check.
  Since v0.3.17 it also covers forest itself; see [`forest self`](#forest-self).

---

## `forest global warm`

Pre-download the binaries for global tools that aren't cached yet, capture their
declared shell integrations, and rebuild the per-shell aggregate.

```bash
forest global warm                          # foreground, with progress
forest global warm gitnow awslogin          # only these (shim or <org>/<name>)
forest global warm --background --quiet     # detach, print nothing — for rc files
forest global warm --background --force     # ignore the throttle
```

Behaviour:

- **`--background`** returns immediately and does the work in a detached child
  with `/dev/null` stdio, so it is safe to call from a shell rc file. Throttled
  to one warm per 30 minutes (`FOREST_GLOBAL_WARM_INTERVAL_SECS` overrides), and
  the slot is claimed atomically before spawning — a burst of terminals produces
  one warm, not one per terminal.
- **`--quiet`** silences the download narration too, not just the summary, so it
  is genuinely safe on the shell-startup path.
- A **single-instance lock** means two warms never download the same tool at
  once, even with `--force`.
- Already-cached tools are skipped, so a repeat warm costs a lockfile read — but
  their **shell snippets are still captured** if missing, which is how a tool
  cached before it declared `include.shell` catches up.
- The aggregate is rebuilt **by warm only**. `forest global update` deliberately
  leaves it alone: snippets are keyed by version, so a bump means the new version
  has nothing captured yet, and rebuilding there removed the tool's integration
  from every new shell until something happened to run a warm. Since `update` also
  runs from the daily background auto-update, that happened unattended.
- A tool whose installed version has no captured snippet falls back to its newest
  captured one rather than dropping out. The entry is annotated with the version it
  came from, and the next warm refreshes it.
- Per-tool failures are reported and don't stop the rest of the toolset.
- `FOREST_NO_GLOBAL_WARM=1` disables warming entirely, including the implicit
  warms that a cold shell start or a skipped `forest-init` would trigger.

### Capturing a declared integration

For each tool with `include.shell.init.<shell>` in its manifest, warm runs
`<binary> <argv>` once per shell and caches stdout at
`components/include/<org>/<name>/<version>/shell/<shell>.sh`. The capture is
bounded — stdin is closed, output is capped at 512 KB, and the child is killed
after 10 s — because it executes third-party code during a warm. Failures are
per-shell and logged at `debug`; they never fail the warm.

## `forest admin projection`

Inspect or change how a Forest server builds and serves release display data.
This command requires a Forest server and CLI newer than v0.3.21. Check
`forest admin projection --help` on the CLI.

| Subcommand | Behavior |
|---|---|
| `get` | Show the settings revision, the requested values, the values after the server's environment overrides, and the overrides themselves. |
| `set` | Replace the requested values. Requires an explicit context, the current revision, and a reason. |

`set` takes `--expected-revision` (use `0` before the first change),
`--reason`, and exactly one of `--generation` and `--disable`.
For a selected generation, `--strong-reads` takes `true` (the default) or
`false`; `--activate` requests activation. Set `--context` explicitly on
every write.

Both require the platform service account, not an organisation admin or runner
token. `FOREST_TOKEN` is sent to the server selected by `--context`; use only
the token for that deployment. Do not put secrets in `--reason`.

A new generation starts with authoritative reads and activation off. A request
to activate before the generation is ready is rejected. An accepted request is
not yet a cut-over: each server moves reads to the generation only after its
own parity samples match and a fresh check shows the scan complete and the
checkpoint at or past the barrier. Re-read settings after
a revision conflict before deciding whether to submit another change.

Both subcommands print one row with these fields. `--format json` prints them
as an array holding one object; an absent value is `null`. The table and
`--format text` show an absent value as `-`.

| JSON field | Table label | Meaning |
|---|---|---|
| `revision` | Revision | Settings revision; `0` means no change has been recorded |
| `desired_generation` | Desired generation | Requested generation, or absent for none |
| `desired_strong_reads` | Desired strong reads | Requested authoritative reads |
| `desired_activate` | Desired activation | Requested activation |
| `effective_generation` | Effective generation | Generation after environment overrides |
| `effective_strong_reads` | Effective strong reads | Authoritative reads after environment overrides |
| `effective_activate` | Effective activation | Activation after environment overrides |
| `override_generation` | Generation override | `FOREST_RELEASE_PROJECTION_GENERATION`, or absent when unset |
| `override_strong_reads` | Strong reads override | `FOREST_RELEASE_PROJECTION_STRONG_READS`, or absent when unset |
| `override_activate` | Activation override | `FOREST_RELEASE_PROJECTION_ACTIVATE`, or absent when unset |
| `override_disabled` | Emergency disable override | `FOREST_RELEASE_PROJECTION_DISABLED` is set |

At revision `0` the server behaves as it did before runtime settings: the
environment flags alone decide, and an unset strong-reads flag is `false`. The
effective values say what each server selects, not which generation is
actually serving reads.
