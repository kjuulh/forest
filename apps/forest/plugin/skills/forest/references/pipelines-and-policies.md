# Pipelines, triggers, approval and policies

## Prefer pipelines

Release by **annotating** and let an anchored trigger start the pipeline. The pipeline encodes dev-before-prod ordering, plan approval and destroy safety. Policies are enforced by the **server**, so what you can rely on depends on the server's version, not your CLI's. Servers running the v0.3.17 change check branch restriction on pipeline stages and `-d` releases, and count only this artifact's dev deploys toward soak. Older servers do neither (see the table below). Unless you know the server has the change, keep the branch check in CI and confirm same-artifact dev exposure at approval. A direct `release -e prod` skips ordering and plan approval; never use it or `-d` to recover from a policy denial.

| Situation | Do this |
|---|---|
| Normal change (CI or local) | `forest release prepare` then `forest release annotate --context-title "<t>" --source-type ci`. The matching trigger runs the pipeline. Where `release create --help` shows `--environment` as optional, `forest release create --source-type ci` does the same in one command. |
| CI on GitHub Actions | `understory-io/forest/.github/actions/release` with **no** `environment`, or `service-release.yml`; both annotate without a direct release call, but triggers can deploy |
| No trigger matches, but the pipeline should run | `forest release create -e <env> --pipeline` (or `forest release release <slug> -e <env> --pipeline`) |
| User asked for exactly one environment | `forest release create -e <env>`. Say that it bypasses the pipeline. |

Version boundary: v0.3.16 and older have the old `create` behaviour; the new routing is in v0.3.17 and newer. A build from source may print an older number, so check `forest release create --help` for an optional `--environment`.

- **Old `create`:** `--environment` is required; annotation skips triggers. `--skip-commit` releases nothing (`show` reports no release intent). Use `prepare` + `annotate` for pipelines.
- **New `create`:** without `-e`/`-d`, or with `--skip-commit`, it prepares and annotates **with triggers**. It makes no direct release call, but a trigger can start the whole pipeline and deploy prod. Explicit `-e`/`-d` without `--skip-commit` preserves direct release with triggers skipped. `--pipeline`/`--force`/`--no-wait`/`--no-health` need a target; they are not trigger controls.
- There is no `--no-release`. To upload without firing triggers, use `prepare` + `annotate --annotation-only`; this does not disable other actors later releasing the annotation.
- **`--pipeline` ignores `-e` and `-d`.** It starts the project's whole pipeline: the first enabled pipeline by name, so there is no way to choose one.
- Existing CLI limitation: `release release --pipeline` still selects or prompts for an environment before starting the pipeline, even though the pipeline ignores that filter. Pass `-e <env>` in noninteractive use; it avoids the prompt, not prod stages.
- **Don't do both.** Annotating in CI (which fires the trigger) *and* passing an `environment` to the release action double-fires or races.

**Proposed releases (server after v0.3.25).** A `github_pull_request` annotation
is plan-only. A successful proposed plan has no approval decision. Neither a
pipeline edit nor a second annotation of its upload can promote it. Use a fresh
release of the merge commit, never `release approve` on the preview.

For component projects, use `release annotate --proposal` (detect it in
`--help`, after v0.3.25). Match `^github_pull_request$` and the PR base branch
with a `use_pipeline: true` trigger targeting the plan environment. Enable a
pipeline with a plan stage for that environment; a plan-only pipeline is
preferred. Keep the ordinary `^ci$` merge trigger separate. No
`forest_github_source` is needed for prepared uploads. The commands and
GitHub Actions example are in
`apps/forest/docs/docs/guides/ci-cd.md#preview-a-prepared-change`.

After v0.3.25 (server-side), proposed releases do not queue behind other
releases for their destination. Each plans read-only on a copy of the latest
state version (no state lock), so several previews and the destination's real
release run at once, bounded only by the worker's Terraform slots. Only real
releases keep per-destination order and the state lock. A newer preview of the
same pull request on the same destination cancels the older one, queued or
running, with `superseded by release <slug>, a newer preview of this pull request`.
Prepared proposals only cancel a preview of the same commit; an older CI job
can upload late, and Forage publishes only plans of the current head or test merge.
After v0.3.26, soak-time policies do not hold proposals (they never deploy);
branch restrictions still do.

After v0.3.25, Forest passes `-concise` to OpenTofu plans and applies (OpenTofu
1.7 and newer). OpenTofu 1.10 and newer omit per-resource progress from PR
excerpts and release logs. Diffs, warnings, errors and summaries remain in
Forest; preview errors are not posted to the PR.

A failed proposed plan (server after v0.3.25) reports OpenTofu's own errors.
The stage error reads `proposed Terraform plan failed; OpenTofu's errors are in
the destination log` (or `init failed; …`), and `forest release show <slug>`
lists up to eight distinct errors in that log as `Error: <summary>
(<file>:<line>) at <address>: <detail>`. Source snippets and evaluated values
are left out; AWS access key IDs and unbroken runs of 40 or more letters,
digits, `+`, `/` or `=` are masked. Notifications and the pull request carry
only the stage error. An older server says only `proposed Terraform plan
failed`; reproduce such a failure by planning the uploaded files locally.

## Inspect before changing anything

```bash
forest project trigger list  -o <org> -p <project>
forest project pipeline list -o <org> -p <project>
forest project policy list   -o <org> -p <project>
forest project policy evaluate -o <org> -p <project> --target-environment prod --branch <branch>
```

Read what they actually do, not their names:

- **`--use-pipeline` selects a pipeline, not a subset of its stages.** After v0.3.25 the trigger's environments guide the choice among enabled pipelines. A pipeline selected for dev can still deploy to prod. Inspect the graph and branch policies before releasing.
- **A destroy plan stage** prints as `plan(<env>, destroy)` in `pipeline list` after v0.3.21. Older CLIs print it as plain `plan(<env>)`, so on those read `destroy` from the stages JSON (or the Terraform that made the pipeline) before releasing.
- **Every regex is unanchored.** Trigger patterns (`--branch`, `--title`, `--author`, `--commit-message`, `--source-type`) and policy `--branch-pattern` are tested with "contains". `--branch main` fires for `feature/maintenance`; write `^main$`. A trigger pattern whose field is missing on the annotation does not match.
- **`policy evaluate` is a partial diagnostic, not release approval.** It has no artifact selector: soak describes the latest successful deploy of **any artifact**, not the artifact you intend to release. A PASS does not prove that artifact has soaked, and an unrelated newer deploy can produce a FAIL. It also exits 0 with `[FAIL]` lines, so neither its exit status nor a PASS is an automation gate. The server evaluates the actual artifact when releasing it.

## Pipelines

Stages are a JSON **object keyed by stage name**. The array form shown in older concept docs is refused (`invalid type: sequence, expected a map`).

```bash
forest project pipeline create -o <org> -p <project> --name rollout --stages-json '{
  "deploy-dev":  {"type": "deploy", "environment": "dev"},
  "plan-prod":   {"type": "plan",   "environment": "prod", "depends_on": ["deploy-dev"]},
  "deploy-prod": {"type": "deploy", "environment": "prod", "depends_on": ["plan-prod"]}
}'
```

| Type | Fields |
|---|---|
| `deploy` | `environment` |
| `plan` | `environment`, `auto_approve` (default false: parks for approval), `destroy` (default false; can't be combined with `auto_approve`), after v0.3.21 `approval_policies` (org policy names, shadow only; see below) and `approvers` (see Approval) |
| `wait` | `duration_seconds` |
| `gate` | `requires: [{signal, in: [...]}]`, `timeout_seconds`, `on_timeout: "fail" \| "proceed"` |
| `policy` | after v0.3.21: `policies` (1-16 org policy names), `routes` (`{"<route>": ["<stage>", ...]}`), `default_route` (required with `routes`), `mode` (`shadow` only); see below |

`depends_on` builds a DAG. Cycles and unknown dependencies are refused, and a failed stage cancels what depends on it. `--stages-file` reads the same JSON from a file, and `pipeline update` and `pipeline delete` exist. For `forest/terraform@1`, the deploy stage applies exactly the plan that was approved.

## Approval

A plan stage with `auto_approve: false` parks as `AWAITING_APPROVAL`. `release create`/`release` and `release show` print the exact command and exit 0; they don't wait for a human.

```bash
forest release show <slug> -o <org> -p <project>        # list attempts; copy its intent UUID
forest release show <intent-uuid> -o <org> -p <project> # read this attempt's plan
forest release approve <intent-uuid> -o <org> -p <project> [--stage plan-prod]
forest release reject <intent-uuid> -o <org> -p <project> -r "<what to change>"
forest release cancel <intent-uuid> -o <org> -p <project> -r "<why>"   # after v0.3.25
```

`reject` acts only on a plan parked awaiting approval. `release cancel` (CLI
and server after v0.3.25; detect it in `forest release --help`) cancels every
destination of the release that is still `QUEUED`, and a pull request
preview's running plan. A real release that has started is left running and
listed as `already running, left alone: <destination>`; the command exits 1
when that is all there was. Cancelling ends the queued stage as failed, so its
downstream stages are skipped.

After v0.3.21 (detect `--page-token` in `release show --help`), approve and reject take a full intent UUID without a terminal; a slug or prefix needs an interactive selection. Older CLIs can silently choose one attempt for a slug. Use the full UUID across versions.

After v0.3.21 a plan stage can name `approvers`: `"plan-prod": {"type": "plan", "environment": "prod", "approvers": ["kjuulh", "admins"]}`. Each entry is the username of a current member of the project's organisation, or `admins` (the org admins when the stage parks). An unknown name, a duplicate or a blank entry is refused on save (`stage 'plan-prod' names approver 'ghost', which is not a member of organisation '<org>'; an approver is a member's username or 'admins'`). Names match exactly, case included. Someone who leaves later is skipped and releases keep running, but every later save of that pipeline, policy or preset (CLI, Forage, Terraform apply) is refused until the name is removed. It decides who is **told**, never who may approve: any member still can. Nothing is sent to approvers yet; the notifications come in a later change. `pipeline list` prints them as `plan(prod, approvers kjuulh+admins)`. An older server drops the field silently, so check `pipeline list` shows it.

Approving changes real infrastructure, so it is the user's decision. Show them the plan; never approve on your own initiative. After approval the coordinator activates the next stage on its next sweep; follow with `forest release show <intent-uuid> --follow`.

## Triggers

```bash
forest project trigger create -o <org> -p <project> --name deploy-main-via-pipeline \
  --branch '^main$' --source-type '^ci$' --use-pipeline
```

Flags: `--name`, `--branch`, `--title`, `--author`, `--commit-message`, `--source-type` (all regexes, ANDed), `-e/--env` and `-d/--dest` (repeatable; after v0.3.25 the environment also selects the pipeline), `--force` (cancel queued releases; it does not bypass policies), and `--use-pipeline`. Older docs show `--target-environment`, `--target-destination` and `--force-release`; those flags don't exist. Triggers fire only on `release annotate` without `--annotation-only`.

### Signed GitHub App sources for Terraform (after v0.3.24)

This requires the matching Forest and Forage builds, not a CLI flag. Detect
activation in the Terraform destination's metadata: look for `forest_github_source`
and `forest_release_project_id`. The source value is a JSON object with `project`
(Forest project name), `repository` (`owner/name`), positive `repository_id`,
exact protected `branch` and optional `exclude` (path or directory prefix).
The project UUID must match `forest_release_project_id`. The enabled GitHub
App connection supplies the installation; optional `installation_id` must
match it. No separate per-repository producer setting is required.

After v0.3.25, look for `github_pull_request` and `github_push` on the
annotation. Forage calls the normal annotate RPC as a service account. Match
the branch and source with `use_pipeline: true` and target the environment.
Use any pipeline and stage names. A PR prefers a pipeline with a plan and no
deploy in that environment; a push prefers one with a deploy. Ties use name
order. A shared pipeline works: the PR skips deploy and destroy stages and
never acquires an approval. Make deploy depend on plan. A push ignores the
pipeline's `auto_approve` flag. The selected pipeline must cover all trigger
environments; Forest runs the full graph.

A Terraform destination may set `forest_merge_auto_approval` to
`on-merge`. A verified GitHub merge approves its successful plan stage when
it is the only plan stage for that environment and every destination in it
opts in. If the commit association has not appeared yet, Forage also looks
for the exact merge commit among recent closed pull requests on the target
branch. A push without a verified merge still waits for manual approval. The
policy does not inspect the planned actions. Require the Forest
preview check on the protected branch so the pull request's plan is reviewed
before merge. Require `Forest preview / <destination> (<branch>)` from the
Forest GitHub App, with the branch required to be up to date. GitHub evaluates
the check on the pull request head. It passes only after a successful preview
of that head's verified test merge. Direct pushes, manual replays, and PR
previews do not use this policy.
The release and GitHub rollout checks show
`auto-approved by policy: GitHub merge` when the policy approved the plan.

A merge gets a separate normal release and its own plan; never approve or apply
the preview. Keep source paths and the lock file committed. Forage uses the
verified GitHub tree, not the repository's `forest.cue` or CI claims.

After v0.3.25 (detect: the release has `forest.commit.*` metadata, or its title
is no longer `Push to <branch>` / `PR #<n>`), GitHub-produced releases carry the
commit message, author, committer, merged or previewed pull request, compare
link and pushing account from the API and signed webhook. The title is the
commit subject (push) or `<PR title> (#<n>)` (preview), so a trigger's
`--title`, `--author` or `--commit-message` regex sees those values.

## Policies

```bash
forest project policy create -o <org> -p <project> --name prod-main-only \
  --type branch_restriction --target-environment prod --branch-pattern '^main$'
forest project policy create -o <org> -p <project> --name soak \
  --type soak_time --source-environment dev --target-environment prod --duration 3600
forest project policy create -o <org> -p <project> --name prod-approval \
  --type approval --target-environment prod --required-approvals 1 --approver kjuulh --approver admins
```

| Type | Server with the v0.3.17 change | Older server (v0.3.16 and before) |
|---|---|---|
| `branch_restriction` | `-e` and `-d` releases refused with `blocked by policy`; pipeline plan/deploy stages fail for that env; queued work rechecks its annotation branch at dispatch and fails if policy changed to disallow it | only `-e` releases checked; `-d` releases and pipeline stages are not |
| `soak_time` | only a successful **deploy** of the **same artifact** to the source env counts; never deployed there means not soaked; direct releases wait `QUEUED`, stages wait | the scheduler counts any artifact's success; pipelines count this artifact but include plan steps; no source success at all passes |
| policy evaluation error | fails closed: release refused, trigger blocked, queued release held | treated as "no policies" |
| `supersede_pending` | newer pending releases replace older ones for the target (`--same-branch-only` to narrow); after v0.3.18 plans only replace plans and deploys only deploys, and a newer terraform plan supersedes an older plan still awaiting approval | same |
| `approval` (after v0.3.21 the CLI creates and updates it: `--type approval` or `external_approval`, `--target-environment`, `--required-approvals` (default 1 on create, required on update), `--approver` repeatable; older CLIs can't) | pipelines only; `approvers` follow the plan stage's rules (members or `admins`, checked on save, tell rather than restrict), and `policy update --type approval` replaces the whole config, so pass `--required-approvals` and every `--approver` again | same |

Since v0.3.17, an applicable branch restriction also rejects absent, empty or whitespace-only branch metadata, even with a permissive pattern. This is a compatibility change from older servers that skipped restrictions when no branch was recorded. The server does not invent provenance from a checkout or default branch, or rewrite historical annotations; projects without an applicable restriction are unchanged.

The v0.3.17 `create` detection also leaves a detached checkout's branch unset instead of recording Git's `HEAD` sentinel. Actual CI branch metadata or an explicit source branch still takes precedence. Older `create` annotations may contain `HEAD`; inspect their recorded provenance rather than treating it as a real branch or rewriting it.

Missing same-artifact source deployment remains a `QUEUED` prerequisite, not approval and not a deadline. Since v0.3.17, `release show` and project release status expose the current artifact-specific blocker on queued steps and ready pending plan/deploy stages. A plan or another artifact's source deploy does not clear it; source success, policy changes and assignment are reflected on the next status read, without storing stale policy errors. A blocker alone is not a failed release. If evaluation fails, status reports that it cannot evaluate policies rather than implying approval. Soak measures time since the deploy succeeded, not whether the service stayed healthy, so review dev health at approval.

`--force` never bypasses a policy. A forced release behind an unmet soak simply stays `QUEUED`. Older docs show `--branch` and `--environment` on these commands; the real flags are `--branch-pattern` and `--target-environment`. `--type approval` (alias `external_approval`) with `--required-approvals` exists only after v0.3.21.

## Release decision policies (after v0.3.21)

Detect: `forest --help` lists `policy`. `forest policy` (alias `policies`) stores an organisation's **release decision policies**: Rhai scripts that return approve, require_human, deny or a route for a release and its redacted plan. They are not the guardrails of `forest project policy`, which work as above. **They never approve, park or deny anything yet**: plan approval stays manual or `auto_approve`.

A plan stage may name them: `"plan-prod": {"type": "plan", "environment": "prod", "approval_policies": ["image-only"]}`. Shadow mode only (`approval_policy_mode: "enforce"` is refused): once the stage's plans succeed, the server evaluates them once per destination release, records the combined decision, and the stage parks or auto-approves exactly as without them. A missing or retired policy, an error or a destroy plan records `require_human`. `release show` prints `policy (shadow): would approve — <reason> [image-only@v3 sha256:…]` under the plan stage (`-v` adds per-policy lines). A "would approve" is not an approval: still show the user the plan before `release approve`. An older server drops the field silently, so check `release show` prints a policy line before relying on it. After v0.3.21 the Terraform provider and Forage's pipeline editor keep the field; older providers refuse it, and an apply from one drops policies set through the CLI.

A pipeline may also have a `policy` stage (after v0.3.21): `"decide": {"type": "policy", "policies": ["route-by-change"], "depends_on": ["deploy-dev"], "routes": {"via-staging": ["deploy-staging"], "skip-staging": ["plan-prod"]}, "default_route": "via-staging"}`. Each routed stage must depend on `decide`, every stage depending on it must be on exactly one route, route names are `a-z0-9-`, and `mode: "enforce"` is refused. Shadow only: it succeeds as soon as its dependencies do and **every stage after it runs**, whatever the policies say, including a deny. The policies run once against the most recent plan stage before it (none: no plan) and record the route they would take. `release show` prints `policy stage (shadow): would route via-staging — <reason> [route-by-change@v2 sha256:…]` under it. Never describe a route as taken or a stage as skipped because of it. An older server refuses the stage (`missing a config`), before v0.3.21 Forage and the Terraform provider can't express it (after it the provider can, and Forage's editor keeps it unchanged on save but can't edit it), and rolling the server back below this version stalls active intents that have one: let them finish or cancel them first.

```bash
forest policy test <script.rhai> --fixtures <dir>          # local only, never contacts a server; exit 1 when a fixture fails
forest policy publish -o <org> --name <name> --file <script.rhai>   # human org Admin (not an app token); compiles first; same content = no new version; max 200 versions
forest policy list -o <org>
forest policy show -o <org> --name <name> [--version <n>]    # script on stdout, metadata on stderr
forest policy retire -o <org> --name <name>                 # org Admin; versions stay readable
```

- Names: 1–63 of `a-z`, `0-9`, `-`, starting with a letter or digit. Scripts: at most 32 KiB, must compile.
- A fixture is one JSON file: `{"release": {...}, "terraform_plan": <terraform show -json>?, "expect": {"outcome": "approve"}}`. Only the outcome is compared. Forest's `image-only` policy and its fixtures are in `apps/forest/crates/forest-policy/fixtures/`.
- Run `forest policy test` before `publish`: the server checks only that the script compiles, not your fixtures. Publish and retire act on shared org config; confirm with the user first.

## Setup and approval guardrails

1. Compare anchored destination selectors in `forest.cue` with `forest destination list -o <org>`.
2. Inspect the whole pipeline and create one anchored trigger (`--branch '^main$' --source-type '^ci$' --use-pipeline`). Trigger environment labels do not limit stages.
3. Configure branch/soak policies. On a server with the v0.3.17 change they guard every path to the environment. On an older one they are additional checks only, so retain CI's allowed-branch condition there; explicit pipeline starts bypass the trigger filter either way.
4. CI builds and pushes the immutable artifact, then `prepare` + `annotate --source-type ci --detect`, with no direct-release `environment` input.
5. Before approving prod, check the annotation's branch/SHA, the exact artifact's successful dev deploy and elapsed time, and the saved plan. Missing evidence means stop, not `--force` or `-d`. Follow the **deploy** stage and verify the running revision ([releases.md](releases.md#proving-a-deployment)).

All of these commands change shared configuration. Propose the exact commands and let the user approve them.

## Presets

An organisation rule set (a preset) gives every project whose `project.metadata.tags` include all of its selector's tags the preset's triggers, pipelines and policies, as ordinary project resources. Check for them before adding a trigger or pipeline by hand: the project may only need a tag in `forest.cue`.

- Tags reach Forest with `forest publish`, and with `forest release annotate` before the release is recorded (forest CLI since v0.3.20; older CLIs sync only on publish). Removing a tag removes the preset's resources.
- After forest-server v0.3.24, `UpdateProject` saves the project fields and preset changes together. If Forest cannot validate or apply the presets, neither the fields nor the resources change. Check the server release, not the CLI version, for this guarantee. Older servers could report a failed sync after saving the project fields and some resources. `forest release annotate` still treats a metadata sync failure as a warning and continues with the registered configuration.
- Override (forest-server since v0.3.20): editing or disabling a preset's resource on the project makes it the project's own, and the preset stops updating it. Deleting the project's copy brings the preset's back at once. A resource the project made itself before taking the tag is already an override. On older servers a preset overwrote edits on its next change.
- To opt one project out of one preset resource, disable it; deleting an unedited one only recreates it. To leave a preset, remove the tag.
- Presets are org configuration: change them where the org manages them (Understory: `infrastructure-forest`), and confirm with the user first.
