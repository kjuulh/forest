# Releases, environments and destinations

Default to the pipeline-first flow in [pipelines-and-policies.md](pipelines-and-policies.md). This file explains the pieces that flow is built from, and the explicit commands for when the user asks for one environment specifically.

## Inspect an existing OpenTofu root locally (after v0.3.22)

Check `forest release prepare --help` for `--native` and `--environment`. Use one standalone `forest.cue` with a distinct exact `forest/terraform@1` destination per environment, `project.env.<env>.config.terraform.root: "."` and a committed provider lock. After v0.3.25 omitting `-e` stages all environments (see `deployments` in the multi-root manifest). Older clients require `-e` and an empty HTTP backend. The new runner writes its own HTTP override. Hosted triggers select by branch; local inspection does not establish authority.

```sh
forest release prepare --native "$(git rev-parse HEAD)" -e dev
```

This prints a private temporary directory, **not** `.forest/deployment`. Inspect `manifest.json` and the tree named by `root`; remove the temporary directory after review. Source comes from Git objects, not local edits. No hooks, `--set`, provider execution, plan or upload. For an unconverted restore commit, `--adoption DIR` takes only `forest.cue` and `forest_override.tf` from a reviewed directory instead of the root recovery override (`restore_backend_override.tf` or `restore_override.tf`). Separate version and lifecycle overrides stay intact; do not duplicate them. Carry forward any required settings from a mixed recovery override. Check module overrides separately. The adoption files are not authenticated by the source SHA.

Check `file()` and `templatefile()` paths against `manifest.json`. `.tftpl` is automatic. For shell text, put each reviewed `.sh` path in `project.env.<env>.config.terraform.include`; no globs. A listed script may be executable in Git but is staged as non-executable text. This does not support a dependency on running a local script.

After v0.3.24, check `forest release annotate --help` for `--native-zip`. For `filename` or `filebase64sha256()` inputs, list each tracked non-executable `.zip` explicitly in `include` (1–65,536 bytes each). Compare the original bytes with the manifest's size and SHA-256. No ZIP discovery, extraction, execution or other binary formats. Older clients reject ZIP includes.

For a separate nested root, set `project.env.<env>.config.terraform.exclude` to exact directory names relative to the project, without a trailing slash. This removes whole subtrees before reading their blobs. Check the `exclude` and `files` entries in the manifest. Never exclude a required module.

Check the staged root with `tofu init -backend=false -input=false -lockfile=readonly` and `tofu validate` **with networking disabled**, no credentials or state, and approved modules and providers already available offline. Disabling the backend alone does not prevent downloads.

Review `import_files` in the manifest: ordinary root files can contain historical imports. Confirm every target is already managed before planning. The local bundle is not a release artifact or proof of permission to release. Ordinary `prepare` leaves these roots out of release staging and fails if there are no other deployments to prepare. In a mixed project, `create` requires an explicit `-e` for an environment without a standalone root; it does not support pipelines, destination selection or `--skip-commit`.

For a separately staged package, `annotate --annotation-only` takes one `--native-zip PATH=SHA256` per ZIP. Use the exact path relative to `.forest/deployment/`, including `ENV/^DESTINATION$/forest/terraform@1/`, and the lowercase hash of the original bytes. `GetArtifactFiles` returns `forest-native-zip-v1:` plus lowercase hex at that same path. Decode before comparing the size and SHA-256 with the reviewed bytes.

When `forest release --help` lists `--validate-only`, use `forest release <slug> --validate-only -d <destination>` for one `forest/terraform@1` destination. It validates synchronously in the handling server worker with the destination's pinned engine and normal provider/network settings, without destination credentials, a state backend, plan, apply or health wait. Older servers reject the new request before creating a release. The worker decodes a native ZIP envelope for staging but has no independent raw pin; verify the manifest and raw hashes before annotate.

## The model

- **Environment**: a logical stage (`dev`, `prod`), organisation-wide. Inspect with `forest environment list -o <org>`.
- **Destination**: a concrete place in one environment, such as an account, region or cluster, with a **type** that decides how it deploys (`forest/terraform@1`, `forest/generic@1`, `forest/flux@1`, `forest/kubernetes@1`, `forest/noop@1`, …). Destinations are shared by every project there, so they name the place, not the service. Inspect with `forest destination list -o <org>` and `forest destination types`.
- **Project → destinations** is declared in `forest.cue`. `destination` is a **regex** over destination names:

```cue
dependencies: "forest/deployment": version: "<published version>"   // the deployment contract; prepare refuses to run without it

project: env: prod: {
	destinations: [{destination: "^prod/.*$", type: "forest/generic@1"}]
	config: service: "my_service"          // merged over the destination's metadata; the project wins
}
// or, with a component that renders manifests:
"my-org": "terraform-service": env: prod: {
	destinations: [{destination: "^infrastructure-prod/", type: "forest/terraform@1"}]
	config: replicas: 3
}
```

An unanchored pattern matches more than intended: `prod` matches `preprod-eu`. Anchor it (`^prod/.*$`), and compare it with `forest destination list` before the first release.

## The three steps

| Step | Command | What it does |
|---|---|---|
| prepare | `forest release prepare [--set k=v]` | Resolves dependencies, **deletes and rewrites** `.forest/deployment/`, and calls component `prepare` hooks. It renders every environment, not only the target. Local only. |
| annotate | `forest release annotate --context-title "<t>" [--source-type ci] [--detect]` | Uploads `.forest/deployment/` from the current directory plus the spec, and records an immutable annotation with git context. Prints a **slug** (e.g. `deadly-amusing-asp`). **Evaluates triggers** unless `--annotation-only` is passed. |
| release | `forest release release <slug> -e <env> \| -d <dest>… [--pipeline]` | Creates a release intent for that artifact. Only one release can be in flight per project and destination; `--force` cancels queued ones (it does not bypass policies). Pull request previews are exempt (server after v0.3.25): see Proposed releases. |

`forest release create -e <env>` does all three for one environment, with triggers skipped (unless `--skip-commit` is supplied). With `--pipeline` it instead runs the whole pipeline. Since v0.3.17, `--environment` is optional: a no-target `create` prepares and annotates with triggers enabled, **which may deploy prod**. Check `create --help`, not a local build's version string. Commit first: the annotation records git context, not proof of the running code.

Useful flags:

- `--set <org>/<component>.<key>=<v>` sets a component's config, and `--set config.<key>=<v>` sets a generic destination's block. Use it for values only CI knows, such as an image tag. Overrides are recorded on the annotation. `--set config.<key>` reaches every environment's block. Once its `stable` branch includes it, `service-release.yml` takes a `set` input: one `--set` value per line, trimmed and passed as one argument (not for secrets: values are logged and recorded on the annotation); detect it by that input in the workflow. Its older `image-tag` input sets only a component's `image.tag`, so a generic destination's ECS `pin_image` needs `set: config.image_tag=<tag>`. A provider gets no commit SHA from a generic destination, so `image_tag_template` with `{sha}` fails there. Once `stable` includes it, `service-release.yml` also takes `image-exists`: a full image reference the release refuses to go ahead without (an ECR reference logs in with the inherited `AWS_ACCESS_KEY_ID`/`AWS_SECRET_ACCESS_KEY` secrets), and its default `forest-version` becomes v0.3.21, which syncs preset tags on annotate. A Lambda passes `image-component: understory/lambda` and `image-tag: ${{ github.sha }}`. Detect both by the `image-exists` input in the workflow.
- `--source-type ci` matches triggers configured for `^ci$`. Without it, CI may be detected or `local` used; inspect the actual filters rather than assuming a laptop annotation cannot deploy.
- `--detect` attributes the release to the commit author in CI rather than the token's owner.
- **Prepared proposals (after v0.3.25):** check that `release annotate --help` lists `--proposal`. Run `forest release prepare` as for the merge job, then `forest release annotate --proposal --detect --context-title "Pull request preview"`. The server and Forage also need the matching update. `--proposal` sets `source_type=github_pull_request`; do not combine it with `--source-type`. Organisation members and app tokens can submit these plan-only uploads. `--detect` reads the PR number, base repository and base branch from the GitHub Actions event; the SHA defaults to the checked-out commit. `--context-pr` (PR URL or number), `--repo-url`, `--commit-branch` and `--commit-sha` override these fields. A local proposal without a PR can plan but stays in Forest. For selection, see [pipelines-and-policies.md](pipelines-and-policies.md); for publication, see [integrations.md](integrations.md).
- `--no-wait` returns once the intent is staged. `--no-health` skips the post-release health watch, and "Health watch timed out" still exits 0.
- `release release --pipeline` retains the environment-selection prompt unless a target is supplied. Use `-e <env>` in noninteractive commands. For ordinary projects this does not fence the pipeline to that environment; inspect every stage.

## Promotion and rollback

Both are re-releasing an **existing** artifact; nothing is rebuilt:

```bash
forest release release <slug> -o <org> -p <project> -e prod
```

- Prefer pipeline promotion: an artifact that passed `deploy-dev` proceeds through the plan approval to `deploy-prod`. Review same-artifact dev success, elapsed time and branch before approval; runtime policy gaps are in [pipelines-and-policies.md](pipelines-and-policies.md). A manual `-e prod` skips pipeline ordering and plan approval.
- A rollback is the same command with the **previous good** slug. Find it in CI logs or the Forage UI, or with `forest release` on a terminal, whose picker marks the latest succeeded release per destination. There is no rollback command, and component `rollback` hooks are not invoked by the CLI.
- Since v0.3.17, `release release` and its `release` shorthand reject `--ref` / `-r` during argument parsing, before release side effects. Older CLIs accepted but ignored them. Select an existing artifact by its annotation slug or `--artifact-id <artifact-uuid>`; a git branch is not an artifact identity.
- `-d <destination>` releases to named destinations. A server with the v0.3.17 change checks branch restriction for their environments; an older one does not. Never use `-d` to get around a policy.

## Looking up a project UUID

After v0.3.21, check for `forest project id --help`, then run
`forest project id -o <org> -p <project>` as an organisation member. It prints
only the project UUID to stdout. Stop on failure: an older server may not
return IDs. A project name, release UUID or destination ID is not a substitute.

## Observing a release

After v0.3.24, look for the **Proposed** badge in Forage’s release graph
and on the release page. This is a plan-only release, not a release waiting
for approval. A completed plan shows **Plan complete**, even if an older
run recorded that it was awaiting approval. You can read its plan, but
Forage offers no approve, bypass or deploy actions for it. The badge comes
from the immutable release annotation, not from the project’s current
pipeline. A release for the merged commit is separate and has its own plan.

Use a snapshot to read a parked plan; `--follow` intentionally waits through approval until the release is terminal.

Since v0.3.17, a follower reads the final intent state before rendering its body, so a completed release does not retain its initial queued blocker. Follow stream errors or a stream ending before a terminal outcome exit nonzero; they are not deployment success. Snapshot mode retains its existing persisted-history fallback.

```bash
forest release show <slug> -o <org> -p <project>
forest release show <intent-uuid> --follow
forest release show <intent-uuid> --watch [--receipt <TOKEN>]
forest release show <intent-uuid> --logs-only > release.log
forest project releases -o <org> -p <project> [--all] [--include-previews]
```

After v0.3.25 `project releases` and Forage's Releases page leave out pull
request previews; pass `--include-previews`, or use the page's **Show pull
request previews** link (`?previews=1`). A preview is still reachable by its
slug and from its pull request's check and comment.

After v0.3.25 each `project releases` heading reads `Release <short-id> <slug>
(<created>) · preview · PR #<n> · commit <sha>`; the last three appear when
the server sends them. Pass the slug or the short ID to `release show`. CLI
v0.3.21 and older only resolve the slug and print `no release has the slug`
for a short ID, so update the CLI.

Webhook-produced pull request previews (server after v0.3.25): opening, reopening, editing,
marking ready, and any new commit (an empty one too) start a fresh preview.
**Re-run** on the PR's Forest check, or **Re-run all checks**, plans the
current head again. A merge applied during a preview no longer fails it as
stale. The preview finishes against the state version it started from, and
its log names the versions.

After v0.3.21, on CLIs whose `release show --help` has `--page-token`, a slug lists every attempt newest first. Continue with the printed token and the same scope. For plan output or logs, select a full UUID or a unique prefix of at least eight hex digits. With `--follow`, `--logs-only` or `--stage`, a multi-attempt slug needs an interactive pick or an explicit UUID. Without a target or terminal, show lists 20 recent attempts by default. A server without exact lookup uses legacy history; pass `-p` if the UUID is outside the organisation's latest 50. Older CLIs without `--page-token` show one attempt for a slug; prefix support depends on what `release show --help` lists.

A scoped OAuth token needs a server with exact release-intent reads before updating this CLI. On an older server the token gets permission denied, not the unsupported-method response that permits fallback.

On servers with release display projections enabled, `--watch` waits briefly
for one committed display change and then takes a snapshot. Use a full UUID and
the receipt from the write if available. A timeout is not a failed deploy;
use `--follow` when you need the actual deploy outcome.

After v0.3.21, `forest admin projection --help` identifies a CLI that can
inspect and change release display settings without changing deployment
configuration. Use `forest admin projection get` with the target context to
inspect the revision and overrides (`--format json` for one object per server;
revision `0` means the environment flags alone decide). `set` needs an explicit context, the
current revision, a reason without secrets, and the platform service account.
Start new generations with strong reads and no activation. Request activation
only after readiness and a separate operator approval; an accepted request is not
yet a cut-over, which each server makes after its own fresh readiness check. A revision conflict
means re-read and confirm the intended change; do not retry blindly.

How to read `release show`:

- **`stages:`** exists only for pipeline releases. Each stage is `PENDING`, `ACTIVE`, `AWAITING_APPROVAL`, `SUCCEEDED`, `FAILED`, `CANCELLED` or `SUPERSEDED`. A plan stage prints the approve command when it parks; after v0.3.18 a plan a newer one replaced shows `[ACTIVE, STALE]` with the reason instead, and no approve command. After v0.3.21 a plan stage with `approval_policies` also prints `policy (shadow): would <approve|require a person|deny> — <reason> [<policy>@v<n> sha256:<hash>]`: what the policies would have decided. It is never acted on; the stage still needs `release approve` unless it has `auto_approve`. A `policy` stage prints `policy stage (shadow): would route <route> — <reason> [...]` (or `would wait for a person` / `would deny`); it has already succeeded and the stages after it run regardless. `SKIPPED` is reserved for routing that is not enforced yet; no server sets it.
- **Approvals.** After v0.3.21 the server records each wait for a human as an approval: a parked plan stage (`<intent>/plan/<stage>`) or a deploy stage held back by `approval` policies (`<intent>/policy/<environment>`). The CLI does not show them yet; read them through `ApprovalService` (`GetApproval`, `ListApprovals`) or `approval` org events. Statuses and close reasons are in the docs site's Approvals reference.
- **`destinations:`** on a CLI after v0.3.22 (detect: the row ends with the stage name in parentheses) lists each destination once, showing the step that ran last — by completion, start, assignment or queue time, the first of equal steps, as Forage's release page chooses it — and names its stage: `✗ [prod] dash0 [FAILED] (deploy-prod)`. During an approval wait that is still the plan (`✓ [prod] prod/eu [SUCCEEDED] (plan-prod)`) while `deploy-prod` is `PENDING`. Older CLIs list one row per step, plan included, so a deployed destination appears twice. Either way, decide "deployed" from the **deploy** stage. This is what `--format json` and `--watch` print too: the schema and each row's `stage_id` are unchanged, the earlier rows are not there, and `--stage <STAGE>` selects that stage's steps before the collapse, which is how to read the plan row of a destination already deployed.
- Steps go `QUEUED → ASSIGNED → RUNNING → SUCCEEDED | FAILED | TIMED_OUT | CANCELLED | SUPERSEDED`. A step left `QUEUED` is usually held by a soak-time policy or by another in-flight release for that destination. After v0.3.25 (server-side) a pull request preview is never held this way and never holds others: previews run alongside each other and alongside the destination's real release, bounded only by the worker's Terraform slots (`FOREST_TERRAFORM_MAX_CONCURRENT`, default 2; a preview waiting for a slot logs `forest: waiting for another Terraform run on this worker to finish`). The plan-guard hold below applies to real releases only. After v0.3.18 (server-side, no CLI flag), a terraform plan step also stays `QUEUED` while another release of the project has an earlier plan for that destination still queued or running, or an approved saved plan (under 7 days old, and not "No changes") that its deploy has not yet applied. `release show` and `project releases` then print `waiting: waiting for release <slug> to apply its plan for <destination> before planning` under the stage, and the log has the same line.
- A retried step (server and CLI after v0.3.21, server with `FOREST_RELEASE_JOBS=on`) prints `attempt <n>` under its destination and one `↻ attempt <n> interrupted: <why>; attempt <n+1> <what it does>` line per interruption. It is back in `QUEUED` or `RUNNING` and needs nothing from you; see the troubleshooting rows below. Only a `QUEUED` release's step is ever claimed: if the release is cancelled or otherwise leaves the queue first, its offered step is never run, and servers after v0.3.21 end it as `withdrawn` within about 10 seconds. Nothing to do.
- `no release intents found`: the annotation may exist without a release. Check whether a trigger matched and whether `--source-type` was set.
- Exit codes: `show` exits 1 if a step failed, timed out or was cancelled. Since v0.3.17 it also exits 1 when a pipeline stage failed or was cancelled, for example blocked by a branch policy; on v0.3.16 and older such a release exits 0, so read the stage lines. It exits 0 while queued, running or awaiting approval. `release`/`create` exit 0 when parked for approval or with `--no-wait`, and 1 when a destination failed.

`forest project releases` renders a plan stage as `deploy(<env>)`; trust `release show` for stage types. Neither command shows the image or SHA running in the service.

## Proving a deployment

A green release says the destination provider reported success. That is good evidence for `terraform` (the apply succeeded) and for providers that wait for convergence. It still is not proof that the new code is serving. Close the loop with what the service itself reports: the running image digest or build SHA on a health/version endpoint, the ECS task definition, the pod image, or the `service_version` stamped on telemetry. Compare it with the commit on the annotation (`source:` in `release show`). Say plainly which of these you checked.

`forest release fail <slug> -r "<reason>" -e <env>` records that a deploy announced by an annotation never happened, when something outside Forest did the deploying.

## Terraform destinations

After v0.3.25, the embedded runner defaults to 64 concurrent resource operations
per plan, including GitHub previews; the apply default remains 10. Set a positive
integer `tf_parallelism` in destination metadata to override both. Older servers
default to 10 for both. The `forest: Terraform plan took … ms` log includes
refresh; source staging, init and saved-plan processing are timed separately.

Forest serializes `init` across embedded runs that share a `FOREST_TERRAFORM_PLUGIN_CACHE_DIR`
on a filesystem that supports file locking. It does not serialize the subsequent
plan and apply commands. An empty cache setting disables this shared cache.

Only enable GitHub sources for trusted same-repository authors. This is not a
sandbox. Review changes to the provider lock. After v0.3.25, `tofu init`
fetches modules normally on the normal and proposed paths: registry modules at
their pinned version, private GitHub modules with `forest_github_modules_secret`
(see `references/secrets.md`). Older servers refuse remote modules without the
module mirror. Inspect the proposed resource
totals in **View plan**; the merge gets a separate plan.

- Module-only mirror (embedded forest-server after v0.3.24; check the running server revision, not CLI help): set `terraform_module_mirror = "required"` only after the operator has mounted `/usr/local/share/forest/terraform-modules` read-only on every eligible worker. The operator supplies `<destination-uuid>/bindings.json` and approved bare Git repositories; destination metadata cannot supply pins. All remote modules, including nested and public ones, need exact pins. Normal and proposed plans stage them without GitHub credentials, and changing or revoking pins invalidates saved plans. Providers use their existing lock and installation path. Use only in a single worker trust domain; the mount is not a sandbox. See `docs/docs/guides/mirror-terraform-modules.md` under `apps/forest`.
- Proposed GitHub plans (after v0.3.24; detect a server that admits `forest_github_source`): use a disposable copy of existing state, with no Forest state credential, and publish an opaque result, not a saved plan. A push to the protected branch gets its own release and saved plan. After v0.3.25 (server-side), a branch tip that got no release within three minutes (a lost webhook) and that GitHub's repository activity records as a non-forced push or merge is released by Forage's reconciler; look for the log `GitHub push produced no release; releasing the branch tip`. See `docs/docs/reference/configuration-files.md#proposed-terraform-plans` under `apps/forest`.
- Engine pin (embedded forest-server after v0.3.21; detect: `forest: verified engine` with version and SHA-256 in the log): destination metadata `forest_opentofu_versions` is a JSON list of `project_id` (UUID), `environment` and stable exact `version` from the operator's read-only OpenTofu catalog. Preserve other entries. A matching pin requires the provider lock; unmatched projects keep the default. Older servers ignore the selector. Confirm fleet support and mirror availability before setting it, then check the logged digest. Plan again if the pin or digest changes. See `docs/docs/reference/configuration-files.md#embedded-terraform-runner` under `apps/forest`.
- Environment (forest-server since v0.3.20): Terraform runs see only system variables from the server, never its database URL, keys, `AWS_*` or `TF_*` settings. Destination metadata values of the form `secret://<org>/<name>` are resolved from organisation secrets before Terraform starts (since v0.3.20; see `secrets.md`), and a missing one fails the release naming the secret. AWS access comes from destination metadata: `aws_role_arn` (assumed via the task role, or via `aws_access_key_id`/`aws_secret_access_key`), `aws_region`, or the explicit opt-in `aws_credentials = "server"`. A release that fails with no AWS credentials on a destination that used to work needs one of those set; changing destination metadata is a shared-state change, so confirm with the user first.
- `forest release drift -e <env> [-d <dest>] [-q]` runs a refresh-only plan against the last successful artifact. It changes nothing. Through v0.3.18 it exits 0 when in sync, 2 on drift and 1 when the check couldn't run; a destination type without a drift check counts as in sync, and drift outranks a failed check, so 0 does not mean every destination was checked. After v0.3.18 it exits 0 only when every destination was checked and is in sync, 2 on drift with no failed check, and 1 when any result is empty, unsupported or failed, which outranks drift elsewhere. Tell them apart by the exit-status line in `forest release drift --help`: the newer one says "every destination checked". After v0.3.21 (server side; detect: the deploy log has `forest: recording refreshed state for <root>`), each successful deploy apply is followed by a refresh-only plan and its apply (skipped, with a warning naming them, when it would remove resources from state), so a release's own computed changes (an IAM role's `inline_policy` after a policy change) no longer show as drift. On older servers, drift that shows only `aws_iam_role.*` `inline_policy` right after a release is that noise. A failed refresh only warns. Hand changes are still absorbed by the next release either way.
- Lock files (forest-server after v0.3.21; detect: a lock-less terraform@1 root's release log has a `forest: warning:` line naming `.terraform.lock.hcl`): destination metadata `terraform_lock_file = "require"` rejects a missing committed lock or one listing other providers than the root uses. `warn` or unset lets planning proceed in those cases. An approved plan with a saved lock still runs `init -lockfile=readonly` at deploy under either setting. For `Provider dependency changes detected` at deploy, check whether OpenTofu rewrites an explicit HashiCorp provider address on every init (for example, `registry.terraform.io/hashicorp/aws`). Drop the hostname in the source declaration, regenerate the lock with `tofu providers lock -platform=linux_amd64 -platform=linux_arm64 -platform=darwin_arm64`, commit it and release again for a fresh plan. Don't change the destination to work around it. A checksum error means the package differs from the one locked; investigate before regenerating.
- `forest state list|versions|pull|unlock|env -e <env>` reaches state outside a release. Users need **Admin**. `pull`/`env` expose secrets. Use these only when asked and never paste the output. Check the active context, project and destination first (`-o`, `-p`, `-d`).
- Local plans (CLI and server after v0.3.21; detect `--plan` in `forest state env --help`): capture `forest state env -e <env> --plan --ttl 30m` in a subshell without tracing. Stop on failure before evaluating exports. Use `tofu init -reconfigure` then `tofu plan` with the root's `backend "http" {}` and separate read-only provider access. The server may advertise a private HTTPS origin for operators; otherwise the internal address still needs Forest network access. Default credentials read but cannot lock. A plan session can release only its own lock and cannot write state. Older servers lack that scope and the CLI refuses the result; don't substitute `--write` or disable locking. `--write` remains for explicitly authorised state changes. A copied password works until expiry (default 1h, max 12h); expiry does not clear a lock.
- State locks (forest-server after v0.3.18; detect: `forest state versions` prints a `holder:` line under `LOCKED by`): the backend records each lock's operation, who and holder (in-process release and replica, remote runner, or the user/app whose `state env --write` or `--plan` credential took it). Forest clears a lock only when its holder is known dead: an in-process release's own lock once its terraform exited, or, before a plan/apply, the lock of an ended release whose replica shut down cleanly (marked stopped) or has been silent for `FOREST_REPLICA_GONE_SECS` (default 1200), or a lock with no recorded holder older than 60 minutes while nothing else runs on the destination. Runner, user and app locks and live replicas' locks are only reported in the release log. After v0.3.21, with `FOREST_RELEASE_JOBS=on`, an in-process release's lock is held as `forest release job <release>/<attempt> (fence <n>)`; the state backend refuses writes from a fence that lost its lease (409, or 423 for a lock), and that lock is cleared when the lease expires. The reaper never removes locks. Older servers record only the lock ID.
- Plan approval applies exactly the saved plan. If state moved since, the deploy fails as stale; re-run the release and review the new plan. After v0.3.18 (server-side) a later release's plan waits for an earlier release's in-flight plan, or its approved, unapplied plan that changes something, at the same destination; a rejected, cancelled, superseded, applied, no-op or 7-day-old plan never holds it. A plan still awaiting approval does not hold a newer one: when the newer plan starts, the older is superseded (a `supersede_pending` policy covers the environment, and with `same_branch_only` the branch matches) or marked stale (`[ACTIVE, STALE]` in `release show`; approve is refused; reject it, then release again for a fresh plan, since releasing the same artifact while it is active returns the stale release). Its saved plan is deleted either way. After v0.3.18 (server-side), a newer release whose commit contains the older one's (from the push chain Forage records as `forest.commit.before`) supersedes it instead: an older unapproved plan, or an older queued plan or deploy step of a terraform destination the newer release is planning, holds a plan for or has applied, ends SUPERSEDED with `superseded by release <slug> (<commit>), which contains this commit and ...`, and its GitHub `Forest / <destination> plan|deploy` checks complete neutral. Unrelated later releases still mark it stale or let it fail.
- Deployment events (forest-server since v0.3.20, server-side; detect: a deploy log line `forest: this apply is classified as <none|infrastructure|rollout> (<n> changed resources)`): before applying, the deploy stage classifies the plan. It is a `rollout` when a workload resource is created or updated beyond tags (the exact types are in `apps/forest/docs/docs/reference/integration-events.md`). A deploy without a plan stage now runs `plan -out` then applies that plan, instead of `apply -auto-approve`. Only a rollout produces an integration event (`deployment.succeeded` or `deployment.failed`), recorded within seconds of the release finishing; org integrations such as a Dash0 sink translate it ([integrations.md](integrations.md)). Plan stages, no-op applies, tag-only and infrastructure-only changes write none. A redeploy that changes nothing produces no marker.
- Logs by stage (forest-server after v0.3.25; detect: `WaitRelease` log lines carry `stage_id`): a release's log replays in written order, the plan stage's lines before the deploy stage's, where older servers interleaved them. Forage shows a deploy stage with its duration, result line (`Apply complete! Resources: …`) and its own log.
- Plan highlighting (Forage after v0.3.25; detect: a `diff` fence in the PR comment): GitHub puts action markers in column zero and shows `~` as `!`. Forest's release plan and live logs highlight actions and resource headers without changing the text.
- Output values (forest-server after v0.3.25; detect: an `Outputs:` or `Changes to Outputs:` block whose entries read `<name> = (value hidden)`): plan output and release logs name Terraform root outputs and whether they change, never their values, whether or not the root declares them `sensitive`. This also applies to releases recorded earlier. Read a value with `tofu output` against the state, not from a release.
- Policy input (forest-server after v0.3.21; detect: a plan-stage log line `forest: policy input recorded (<n> changed resources, image-only: <true|false>)`): after a Terraform plan stage saves its plan, Forest records a redacted form of it for release policies (attribute names, not values, apart from image references). Destroy plans, a failed read and a read over 120 s are not recorded and log `forest: no policy input for this plan: <reason>`. Nothing acts on it yet; see `docs/decisions/policy-decisions.md`.

## Failure modes

| Symptom | Cause | Next step |
|---|---|---|
| `the 'forest/deployment' contract is not in your dependencies` | prepare needs the deployment contract | add `"forest/deployment": version: "<published>"` (`forest components show forest/deployment`) |
| `blocked by policy '<name>': branch '…' does not match …` | branch_restriction on the target environment | release a build from an allowed branch; don't route around it with `-d` |
| `branch metadata is absent or empty` (since v0.3.17) | target branch restriction requires recorded provenance | produce a fresh annotation with the actual source branch; do not invent it from a default/current branch or edit historical annotations |
| `interrupted by forest-server shutdown` (servers after v0.3.18; older ones say `release heartbeat lost`) | the server was stopped and the release outlived its drain window (`FOREST_DRAIN_TIMEOUT_SECS`: default 1200s after v0.3.21, 90s in v0.3.21 and earlier); with `FOREST_LIFECYCLE=ecs` (after v0.3.21) a deploy waits up to 20 min for the newest step, but a forced stop still drains only ~85s; it is failed, never re-queued, unless the server runs with `FOREST_RELEASE_JOBS=on` (after v0.3.21), which retries it instead | check the destination, then re-run the release. For terraform, servers after v0.3.18 release the interrupted release's lock once terraform is stopped; on older ones, if the next release reports the state locked, `forest state unlock` (Admin, ask first) |
| `release interrupted: its forest-server replica stopped renewing the release's lease` (servers after v0.3.21, when a replica without `FOREST_RELEASE_JOBS=on` expires the job of one that has it) | the replica running the release was stopped, lost or cut off from the database; it stopped its own terraform and its lease ran out | check the destination, then re-run the release. The job's terraform state lock is already released |
| step back to `QUEUED`/`RUNNING` with `attempt 2` and a `↻ attempt 1 interrupted: …` line in `release show` (servers after v0.3.21 with `FOREST_RELEASE_JOBS=on`) | the step was interrupted (lease expired, or its replica shut down past the drain window) and is being retried: a plan plans again, an apply that never started runs again, an apply that had started only re-plans | wait; don't re-run it. Newer releases for the destination wait for the retry; if it stays queued (no replica runs releases in-process), cancelling it frees the destination |
| `interrupted N times; last: <why>` (same servers) | the step hit the retry limit: 3 attempts in all, and only 1 more after an attempt that had started applying | check the destination (`forest release drift`, or the deploy log), then re-run the release |
| `apply was interrupted after it started; the re-plan has N changes left; review it and release again` (same servers) | an apply was interrupted mid-way, and the retry's re-plan (in the deploy log) shows changes still to make; Forest never applies a plan nobody approved after a half-done apply | read that plan in the deploy log; if it is what you meant to apply, release again for a fresh plan |
| `… there is no saved plan to apply (… discarded after an apply that was interrupted once it had started …). Refusing to re-plan and apply something nobody approved — re-run the release` (servers after v0.3.21) | an apply was interrupted after it started applying and a server without retries (older, or `FOREST_RELEASE_JOBS` off) ran the queued release; the interruption discarded the saved plan so it is never applied twice | check the destination, then re-run the release for a fresh plan |
| `the release ran longer than the run cap of <n> minutes` (servers after v0.3.21 with `FOREST_RELEASE_JOBS=on`) | the release ran past `FOREST_RELEASE_JOB_RUN_CAP_MINUTES` (default 180) and its own replica interrupted it | look for a hung provider or an unusually large change, then re-run |
| `Error acquiring the state lock: HTTP remote state already locked` | another run holds the terraform state; after v0.3.18 the Lock Info `Who` names the holder (`forest release <id> on <replica>`, a runner, or `user:<id>`) | `forest state versions -e <env>` (Admin) shows the holder and its release status, and the release log says why the lock was kept. If that release is running or its replica alive or only silent, wait. A person's or runner's lock is never cleared automatically: ask them, or `forest state unlock` (Admin, ask first) |
| step stays `QUEUED` | soak_time not met, or another real release in flight (previews never wait, after v0.3.25) | since v0.3.17, read the artifact-specific `blocked:` reason in `release show`; inspect its successful source deploy and elapsed time. `policy evaluate` remains partial any-artifact diagnostics, not approval |
| `no release intent found for slug` | annotation with no release | check triggers and `--source-type`; see [pipelines-and-policies.md](pipelines-and-policies.md) |
| `The input device is not a TTY` | a picker or prompt needs `-o`/`-p`, a slug or other flags | pass them explicitly |
| `failed to find upstream component` during prepare | a dependency version is a range or unpublished | pin an exact published version ([components.md](components.md)) |
| `TimedOut` | runner never started (5 min) or ran over an hour | check the provider and destination metadata; release again |
