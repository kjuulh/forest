# Destinations

A destination is a physical or logical deployment target within an environment. It's where your code actually runs.

## What Is a Destination?

While an [environment](environments.md) is a logical stage (dev, staging, prod), a destination is a specific place within that stage:

- A Kubernetes cluster
- A Terraform workspace
- An ECS service
- A Flux GitOps repository

Each destination has a **type** that determines which component handles its deployment hooks.

## Creating Destinations

```bash
forest destination create \
  --organisation my-org \
  --name k8s-prod-eu \
  --environment prod \
  --type forest/kubernetes@1

forest destination create \
  --organisation my-org \
  --name infrastructure-prod \
  --environment prod \
  --type forest/terraform@1
```

## Destination Types

Destination types follow the format `{provider}/{name}@{version}`:

```bash
# List available types
forest destination types
```

Common types:

| Type | Description |
|------|-------------|
| `forest/flux@1` | GitOps deployment via Flux v2 |
| `forest/kubernetes@1` | Kubernetes deployment via manifests |
| `forest/terraform@1` | Terraform apply/plan |

## Terraform environment and AWS identity

Since v0.3.20, a `forest/terraform@1` run sees only system plumbing from forest-server's environment: `PATH`, `HOME`, temp directories, locale, time zone, CA bundle and proxies. It does not see the server's database URL, keys, `AWS_*` settings or `TF_*` settings. A project's Terraform is code its authors control.

AWS access comes from the destination's metadata:

| Metadata | Effect |
|---|---|
| `aws_region` | Sets `AWS_REGION` and `AWS_DEFAULT_REGION` for the run |
| `aws_role_arn` | Terraform assumes this role. Without keys, it assumes it with forest-server's task role (the container credentials are passed for this) |
| `aws_role_arn` + `aws_access_key_id` + `aws_secret_access_key` | Assumes the role starting from those keys; the task role is not passed |
| `aws_credentials = "server"` | Opt-in: the run uses forest-server's own AWS identity directly. Use only for destinations that truly need it, since it lends every project on that destination the server's permissions |

A destination with none of these gets no AWS credentials. Through v0.3.19, every run inherited the server's whole environment, including its AWS identity. A destination that relied on that now needs `aws_role_arn`, or `aws_credentials = "server"`.

### Separate plan and apply credentials

A plan can run before anyone approves the Terraform code. Give it a
read-only identity; reserve the write identity for deploying a saved plan.
[Terraform phase credentials](../reference/organisation-secrets.md#terraform-phase-credentials)
describes the opt-in settings. Existing destinations keep their current
authentication until they opt in.

This separates the credentials Forest gives each command. It is not a
sandbox: it does not stop Terraform code accessing credentials or services
that it can reach outside its process environment. Split destinations skip
the best-effort refresh after apply so deploy performs only the saved plan.

## Terraform output values

After v0.3.25, a release never shows the value of a root output. OpenTofu prints
every output that is not declared `sensitive`, in the plan's "Changes to
Outputs" and again after the apply, and roots export credentials that way. Plan
output and release logs keep each output's name and whether it changes, and
replace the value with `(value hidden)`. Outputs that OpenTofu already hides
keep its own `(sensitive value)` or `<sensitive>`. Releases recorded by older
servers are shown the same way. Resource attributes are not affected: mark
those sensitive in the provider or root.

## Terraform engine

The embedded runner normally uses the server's default executable. After v0.3.21,
a destination can select a mirrored OpenTofu release for one project and
environment. The [binding](../reference/configuration-files.md#embedded-terraform-runner)
matches the project UUID and environment exactly. Other projects sharing the
same destination keep the server default and their existing provider lock policy.

Operators publish approved versions on a read-only mount. Adding a version
does not require a Forest release. The runner checks the executable against
the operator's digest and verifies its engine, version and platform before
use. A matching pin requires a committed provider lock. The same executable
runs the job, including drift checks and refresh after apply. A deployment
checks the saved plan's version and digest again. Changing, adding or removing
the pin requires a fresh plan.

Upgrade every replica before setting a binding. Older servers ignore the
selector. Verify `forest: verified engine` and the expected version and
digest in the log. Drain pending plans before rolling back.

## Terraform module sources

The [optional module mirror](../reference/configuration-files.md#terraform-module-mirror)
lets operators approve exact Git commits for a destination and project.
Provider lock files do not pin Terraform modules. The embedded worker stages
only the approved module trees and makes Terraform resolve them as local
paths. It never authenticates to GitHub. A proposed plan can use the same
approved module sources as a normal plan, but cannot add a new module pin.

The mirror is not a sandbox. Terraform and its providers run with the
worker's filesystem access. Only install it on workers whose jobs are all
trusted with the mirrored source. See [Mirror private Terraform
modules](../guides/mirror-terraform-modules.md) to prepare and mount a bundle.

## Terraform lock files

After v0.3.21, a `forest/terraform@1` destination holds each root to its committed
`.terraform.lock.hcl` during planning and when there is no separate plan stage, as its
`terraform_lock_file` metadata says:

| `terraform_lock_file` | A root without a lock file | A lock listing other providers than the root uses |
|---|---|---|
| `warn`, or unset | warning in the release log; `init` installs the newest versions the constraints allow | warning after `init -lockfile=readonly` fails; a plain `init` rewrites the lock |
| `require` | the release fails before Terraform runs | `init -lockfile=readonly` fails the release |

"Other providers" means one missing, one the root no longer uses, or a provider address OpenTofu
rewrites. Hashes `init` adds for another platform pass. Wrong hashes, or a
locked version outside the constraints, fail `init` under either setting. Any other value of
`terraform_lock_file` fails the release.

When applying an approved plan that saved a lock, Forest restores that lock and runs
`init -lockfile=readonly` under either setting. A plan made under `warn` can still fail at deploy
if OpenTofu needs to rewrite its saved lock on every init.
[Lock Terraform providers](../guides/lock-terraform-providers.md) explains how to fix the root.

## Terraform state

A `forest/terraform@1` destination keeps state in forest-server, behind a
private HTTP backend on `FOREST_TERRAFORM_V1_HOST`. Each request needs a
credential signed for one state; releases get one automatically. An operator
can use [forest state env](../reference/cli.md#forest-state) from a machine
that can reach the backend. A private HTTPS proxy can provide that path
without putting state on Forest's public API. Its operator and the network
between the proxy and Forest can see plaintext state and credentials.

The encrypted backend is exercised only in tests. It does not convert existing
state or plans, or protect existing backups. A registered protected binding
never returns to plaintext if its settings are unavailable.

| Server variable | |
|---|---|
| `FOREST_TERRAFORM_V1_EXTERNAL_HOST` | Base URL used by releases and, by default, operators. |
| `FOREST_PROTECTED_STATE_ENABLED` | Default `false` (`--protected-state-enabled`). Allows the protected backend for registered test bindings with an installed provider. It does not register or activate a binding. |
| `FOREST_PROTECTED_STATE_GC_ENABLED` | Default `false` (`--protected-state-gc-enabled`). Allows object deletion in isolated tests only. Do not enable on a live or restored installation: recovery cannot yet prove which abandoned objects are safe to delete. |
| `FOREST_TERRAFORM_V1_OPERATOR_HOST` | After v0.3.21 (`--terraform-operator-host` in server help). Optional `https://host[:port]` for the state, lock and unlock URLs returned by `forest state env` only. No user information, path prefix, query or fragment. An invalid value stops startup. Does not create a route or change which credentials the backend accepts. |
| `FOREST_TERRAFORM_STATE_SIGNING_KEY` | Base64, at least 32 bytes. Signs state credentials. Its own secret, so rotating `ACCESS_TOKEN_SECRET_KEY` does not revoke state credentials and rotating this does not sign anybody out. **Optional:** unset, forest derives the key from `ACCESS_TOKEN_SECRET_KEY` and logs a warning at startup. Rotating it revokes every outstanding state credential, including a running apply's, so rotate when nothing is applying. |
| `FOREST_TERRAFORM_STALE_LOCK_MINUTES` | Default 15 (flag `--terraform-stale-lock-minutes`). How long a lock with no recorded holder must have been held before a release may clear it; never less than 60 minutes; see [State locks](#state-locks). Forest-server after v0.3.18. |
| `FOREST_REPLICA_GONE_SECS` | Default 1200, minimum 120 (flag `--replica-gone-secs`). Seconds without a heartbeat after which a server replica that did not shut down cleanly (crash, kill, stall) counts as gone, so the locks its ended releases left can be cleared. `FOREST_REPLICA_NAME` (else `HOSTNAME`) names the replica. Forest-server after v0.3.18. |

| `FOREST_TERRAFORM_PLUGIN_CACHE_DIR` | Provider plugin cache shared by every run, so `init` installs a provider once per server process instead of on every plan and apply. Default `<tmp>/forest/terraform-plugin-cache`; an empty value turns it off. After v0.3.21 a cached provider is used only when the root's lock file already lists its hash; otherwise `init` downloads and verifies it (before, `TF_PLUGIN_CACHE_MAY_BREAK_DEPENDENCY_LOCK_FILE` let any cached package in). Nothing prunes old provider versions; the cache is cleared when the server's disk is. |

Generate one with `openssl rand -base64 32`.

### Proposed plans

A proposed GitHub release plans against a disposable copy of the destination's
state. It does not get a Forest backend credential or lock shared state. Its
visible result omits resource values and raw addresses. A merge creates a
separate release with a fresh plan, not an approval of the preview.
See [Proposed Terraform plans](../reference/configuration-files.md#proposed-terraform-plans)
for requirements and limits. The copy is private to the worker user; it is not
a sandbox for untrusted code.

### State locks

Ordinary Terraform releases lock the state for plans and applies. Since forest-server after
v0.3.18 the backend keeps what Terraform sends with the lock (ID, operation,
who, version, created) and who took it: an in-process release and the server
replica running it, a remote runner and its release, or the person or app
whose `forest state env --write` or `--plan` credential was used. A run that finds the
state locked shows that holder in Terraform's "Lock Info"
(`Who: forest release <id> on <replica> (<terraform's who>)`), and
`forest state versions` prints it under `LOCKED by <lock id>`:

```text
LOCKED by c7081117-...
  holder: forest release a2fe3766-... on ip-10-0-1-23#5f0c9a1e
  release: a2fe3766-... (failed)
  operation: OperationTypeApply
  who: root@ip-10-0-1-23
  since: 2026-11-19T14:02:11+00:00
```

Older servers record only the lock ID, so `versions` prints just the first
line, and a lock taken before the upgrade has no recorded holder.

Each replica records a heartbeat every 30 seconds. A replica that drains at
shutdown and stops every release it ran marks itself stopped; a replica that
just goes quiet (crash, kill, a stalled database connection) counts as gone
only after `FOREST_REPLICA_GONE_SECS` (default 1200) without a heartbeat,
because a stalled replica may still be applying. Forest clears a lock only
when its holder is known to be dead:

- When an in-process release fails, including one the drain interrupts at
  shutdown, the replica running it releases that release's locks once its
  Terraform process has exited or been killed.
- Before an in-process plan or apply, and before handing a release to a
  remote runner, forest checks the destination's state lock and writes what
  it found to the release log. It releases a lock only when it belongs to an
  in-process release that has ended and whose replica is stopped (at once,
  the usual case after a redeploy) or gone, or when it has no recorded holder,
  is older than 60 minutes (or `FOREST_TERRAFORM_STALE_LOCK_MINUTES` if
  higher) and no other release on the destination is assigned or running.
- Everything else is left and reported: a release still running
  (`locked by release <id> on replica <r>, still running`), an ended release
  whose replica is still alive (`..., still alive`) or only silent
  (`..., not heard from since <time>`), a remote runner's lock,
  and a person's or app's lock (`locked by user:<id> since <time>; clear it with
  forest state unlock`).

The release reaper fails releases that lost their heartbeat or ran too long,
but never removes their locks: Terraform may still be applying.

If a run still reports the state locked, `forest state versions` names the
holder; `forest state unlock` (Admin) clears it by hand once you know it is
not in use.

## Mapping in Configuration

In `forest.cue`, destinations are mapped per environment:

```cue
env: {
    prod: {
        destinations: [
            {destination: "k8s-prod-eu", type: "forest/kubernetes@1"},
            {destination: "k8s-prod-us", type: "forest/kubernetes@1"},
            {destination: "infrastructure-prod", type: "forest/terraform@1"},
        ]
    }
}
```

Destination names support glob patterns in trigger configurations — for example, `infrastructure-prod.*` matches all destinations starting with `infrastructure-prod`.

## Release Targeting

When releasing, you can target by environment (all destinations) or specific destinations:

```bash
# Release to all destinations in prod
forest release release --environment prod

# Release to specific destinations
forest release release --destination k8s-prod-eu --destination k8s-prod-us
```

## Destination State

View what's currently deployed to each destination:

```bash
forest project releases --organisation my-org --project my-service
```

This shows the current release state per destination — what version is deployed, when it was last updated, and the release status.

## CLI Commands

```bash
forest destination create --organisation my-org --name k8s-dev --environment dev --type forest/kubernetes@1
forest destination update --organisation my-org --name k8s-dev
forest destination delete --organisation my-org --name k8s-dev
forest destination list --organisation my-org
forest destination types
```

## Drift (`forest/terraform@1`)

Terraform state records what forest last applied. It doesn't tell you whether someone has changed a resource in a console since. To check:

```bash
forest release drift --environment dev              # every destination this project deployed to
forest release drift -e prod -d prod/eu-west-1/core # one destination
```

For each destination the server takes the artifact of that destination's last successful deploy and runs `terraform plan -refresh-only -detailed-exitcode -lock=false` against it. It changes nothing: no state write, no lock, so it can't block or be blocked by a release.

An apply can move attributes it did not set: changing an IAM role's inline policy changes what the role itself reports. On servers up to v0.3.21, state kept the old value, so the first drift check after such a release reported the release's own change as drift. On later servers, after each root's apply succeeds, the deploy step plans a refresh-only change for that root in the same job and applies it, recording what the provider reports. If the refresh would remove a resource from state (an eventually consistent API can briefly report a just-created object as missing), it records nothing and the log names the addresses. The deploy log shows it as `forest: recording refreshed state for <root>` and how long it took. It is best effort: if it fails or the step is interrupted, the log says so, the deploy still succeeds, and the next drift check may report that release's own changes.

This narrows what drift can see. A change someone makes by hand is reported only until the next release, because every deploy apply records the refreshed state, with or without this step. To keep an extra grant from being absorbed, the configuration has to own the whole set, for example with `aws_iam_role_policies_exclusive`.

The exit status is `0` only when at least one destination was checked and every
result is in sync. It is `2` when drift was found and no check failed (the
refresh-only plan is printed unless `--quiet` is set). It is `1` for an empty,
unsupported, unknown or failed result, or an RPC failure. An incomplete check
takes precedence over drift elsewhere; unsupported destination types are not a
clean result.

That is the behaviour after v0.3.18. Through v0.3.18 an unsupported destination
type counts as in sync and drift outranks a failed check, so `0` does not mean
every destination was checked. The exit-status line of `forest release drift
--help` says which one a CLI has.

In CI, check that `forest release --help` lists `drift` before relying on it:
CLIs before v0.3.14 don't have the command.

The request is `forest.v1.ReleaseService/CheckDrift` with `project`
(`organisation` and `project`), `environment`, and optional `destination`.
The response contains per-destination status, artifact ID, output and error.
It does not annotate, apply or release anything. An environment without a
successful deploy has no comparison baseline and fails.

The check runs synchronously in the request. Scheduling it and showing the result in forage are follow-ups.

