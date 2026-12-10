# Pipelines

A pipeline is a project's rollout as a DAG of stages: deploy to dev, wait or plan, then deploy to prod. Releasing through a pipeline is the normal path. It keeps the environment order, the plan approvals and the [policies](policies.md) the project configured, where a direct `--env prod` release skips the ordering and the approvals.

## Defining stages

Stages are a JSON **object keyed by stage name**:

```bash
forest project pipeline create -o my-org -p my-service --name rollout --stages-json '{
  "deploy-dev":  {"type": "deploy", "environment": "dev"},
  "plan-prod":   {"type": "plan",   "environment": "prod", "depends_on": ["deploy-dev"]},
  "deploy-prod": {"type": "deploy", "environment": "prod", "depends_on": ["plan-prod"]}
}'
```

`--stages-file <path>` reads the same JSON from a file. A JSON array is refused (`invalid type: sequence, expected a map`).

| Type | Fields |
|---|---|
| `deploy` | `environment` |
| `plan` | `environment`, `auto_approve` (default `false`), `destroy` (default `false`), `approval_policies` (default none), `approval_policy_mode` (`shadow`, the default and only mode), `approvers` (after v0.3.21, default none; see [Approvers](#approvers)) |
| `wait` | `duration_seconds` |
| `gate` | `requires: [{signal, in: [...]}]`, `timeout_seconds`, `on_timeout: "fail" \| "proceed"` |
| `policy` | After v0.3.21. `policies` (1 to 16 organisation policy names), `routes` (route name to the stages it enables, default none), `default_route` (required with `routes`), `mode` (`shadow`, the default and only mode). See [Policy stages](#policy-stages-shadow-mode) |

`depends_on` builds the DAG, and stages without dependencies start immediately. Cycles, unknown dependencies, a deploy or plan stage without an environment, a gate without requirements or timeout, a `destroy` plan with `auto_approve`, and a policy stage whose routes break the rules below are all refused.

## Stage lifecycle

```
PENDING → ACTIVE → SUCCEEDED
                 → FAILED      (dependent stages are CANCELLED)
                 → SUPERSEDED
plan:     ACTIVE → AWAITING_APPROVAL → SUCCEEDED | FAILED (rejected)
policy:   PENDING → SUCCEEDED      (shadow: at once, when its dependencies succeed)
```

`SKIPPED` is reserved for a stage on a policy route that was not taken. No server produces it until routing is enforced; one that reads it treats the stage as finished and skips the stages after it.

On a server with the v0.3.17 [policy enforcement changes](policies.md), a stage for an environment with a branch restriction **fails** for a disallowed branch before a plan is offered for approval, and an unmet same-artifact deploy soak waits and is re-checked. Released v0.3.16 servers do not enforce pipeline branch restrictions and can count plans toward soak; confirm the server revision before relying on these checks.

## Plan stages and approval

With `auto_approve: false`, a plan stage parks as `AWAITING_APPROVAL` once the plan completes. `forest release show <slug>` prints the plan output and the command to approve it:

```bash
forest release approve <slug> -o my-org -p my-service [--stage plan-prod]
forest release reject  <slug> -o my-org -p my-service -r "<what to change>"
```

For `forest/terraform@1` destinations, what you approve is what gets applied. The plan stage saves the binary plan with the provider lock file, and the deploy stage of the same release applies **that file** without planning again. If the state changed in between, terraform refuses the stale plan and the deploy fails; re-run the release and review the new plan. Saved plans are deleted once their apply is attempted, and pruned after 7 days if never applied.

### Approvers

After v0.3.21 a plan stage can name who should be told when it waits for approval:

```json
"plan-prod": {"type": "plan", "environment": "prod", "approvers": ["kjuulh", "admins"]}
```

Each entry is the username of a current member of the project's organisation (matched exactly, case included), or `admins`, which means the organisation's admins at the time the stage parks. The list is checked when the pipeline or org preset is saved: an unknown name, a duplicate or a blank entry is refused, so a typo can't leave a wait that tells nobody. Someone who leaves the organisation later is skipped, and releases keep running, but every later save of that pipeline or preset (CLI, Forage, a Terraform apply) is refused until their name is removed.

Approvers are told; they are not the only ones who may approve. Any member of the organisation can still approve or reject the plan. Forest stores the list now; the notifications that use it arrive in a later release, and with no list nobody new is told, as before.

### Approval policies (shadow mode)

After v0.3.21 a plan stage can name the organisation's [release decision policies](policies.md#release-decision-policies):

```json
"plan-prod": {"type": "plan", "environment": "prod", "approval_policies": ["image-only"]}
```

When every plan of the stage has succeeded, Forest runs each named policy once against each destination's release: its project, environment, destination, branch, commit, source type, annotator and the redacted plan recorded for the saved plan that would be applied. It combines the results, strictest first (deny, then require a person, then approve), and records the decision. A policy that does not exist or is retired, a script error, a timeout, or a plan that could not be read counts as "require a person". A `destroy` plan is never judged by a policy: its decision is always "require a person".

The decision is **shadow only**. The stage parks as `AWAITING_APPROVAL`, or auto-approves with `auto_approve: true`, exactly as it would without the policies, so combining the two is allowed: it records what the policies would have done. `approval_policy_mode: "enforce"` is refused when the pipeline is created or updated. `forest release show` prints the decision under the plan stage:

```text
  ⏸ plan-prod: plan(...) [ACTIVE, AWAITING_APPROVAL]
    policy (shadow): would approve — only container or function images change [image-only@v3 sha256:4f1c2a9b]
```

With `-v` it also lists each policy's result per destination. Container image moves are not part of the input yet (`images` is empty), so a policy judges images from the plan.

So that one release's apply doesn't make another's saved plan stale, a plan stage for a `forest/terraform@1` destination waits while another release of the same project holds that destination:

- its plan for the destination was approved (or auto-approved), changes something, is under 7 days old, and its deploy stage has not finished yet (still pending behind other stages, queued or running); or
- its plan for the destination was queued earlier and is still queued or running.

While it waits, the plan step stays `QUEUED` and says why: `forest release show` and `forest project releases` print `waiting: waiting for release <slug> to apply its plan for <destination> before planning` under the plan stage, Forage shows the same on the release, and the step's log has the line once. While an earlier plan for the destination is still queued or running, it says `waiting for release <slug> to finish planning <destination> before planning` instead. It plans against fresh state once that deploy finishes, or once the other plan is rejected, cancelled (for example because an upstream deploy failed), superseded, discarded, or older than 7 days.

A plan that changes nothing ("No changes.") never holds the destination, nor does a plan nobody has approved. Planning is read-only, so a forgotten approval must not stall every later release. Instead, when a newer plan for the destination starts, each older plan still awaiting approval is retired, so only the newest plan can be approved:

- if a [`supersede_pending`](policies.md) policy covers the environment, the older plan stage is **superseded**, and so is its deploy. With `same_branch_only`, this applies only to an older release from the same branch;
- otherwise the older plan is marked **stale**. It stays parked, `release show` shows `[ACTIVE, STALE]` with the release that replaced it, approving it is refused. Reject it, then release again for a fresh plan: releasing the same artifact while the stale release is still active returns that release instead of starting a new one.

Either way its saved plan file is deleted. Deploy stages, releases without a plan stage, and destination types that save no plan never wait for this. (Server behaviour after v0.3.18.)

A `forest/generic@1` destination whose provider seals plans (for example the grund provider) is held the same way: its sealed plan counts as a saved plan that changes something, so a release plans only after an earlier release's deploy to that destination has finished. A provider can also report a deploy failure as a **stale plan**: the destination changed after the approved plan. Forest then doesn't fail the pipeline outright:

- if a later release of the same project is headed for that destination, the deploy stage is **superseded**, with the reason `superseded by release <slug>: <destination> changed after this release planned, and <slug> releases it next`, and the stages after it are superseded too;
- otherwise the release plans again once: its plan stage runs afresh (and parks for approval again unless it auto-approves), and the deploy stage shows `re-planning: <destination> changed after the approved plan…` until it runs. If the destination moves again, the deploy fails.

A newer release counts only while it is still active, or once its deploy to that destination has succeeded; a failed, rejected or cancelled one supersedes nothing. When a `supersede_pending` policy with `same_branch_only` covers the environment, only a newer release from the same branch counts. A replan also re-runs any gate or wait between the plan and the deploy (never another deploy stage), and waits while another deploy stage is still applying the same plan.

At dispatch, a `forest/generic@1` deploy is also checked against newer releases of the same project for that destination. If a newer release's deploy has succeeded there, the older deploy is **superseded** (`superseded by release <slug>: a newer release is already deployed to <destination>…`) instead of running. If a newer deploy is only queued, assigned or running, the older one waits, so it still lands if that newer deploy fails. Under a `supersede_pending` policy with `same_branch_only`, only newer releases from the same branch count. Two deploys never run against one such destination at once: a deploy stays queued while another deploy to it is assigned or running. (This check is made at dispatch, not under a database lock, so two scheduler replicas dispatching in the same instant could in theory both pass it.) This holds however the older deploy was delayed (a soak policy, approval or the plan guard), so a backlog never lands an older artifact over a newer one. To roll back, release the older artifact again: that creates a newer release.

On its own, the guard makes a burst of releases plan and deploy one at a time, every one of them. To have a burst collapse to its newest release, add a [`supersede_pending`](policies.md) policy for the environment. (Gitea fork server, after dc877a6.)

A plan stage with `"destroy": true` plans the removal of everything the project manages at that environment's terraform destinations, and its output starts with a `DESTROY PLAN` banner. It can never be auto-approved. Resources with `prevent_destroy` make it fail, which is the intended outcome for anything holding data.

## Policy stages (shadow mode)

After v0.3.21 a `policy` stage is a decision point in the DAG. It names organisation [release decision policies](policies.md#release-decision-policies) and the routes it may take, each listing the stages it would enable:

```json
{
  "deploy-dev":     {"type": "deploy", "environment": "dev"},
  "decide":         {"type": "policy", "policies": ["route-by-change"], "depends_on": ["deploy-dev"],
                     "routes": {"via-staging": ["deploy-staging"], "skip-staging": ["plan-prod"]},
                     "default_route": "via-staging"},
  "deploy-staging": {"type": "deploy", "environment": "staging", "depends_on": ["decide"]},
  "plan-prod":      {"type": "plan", "environment": "prod", "depends_on": ["decide"]}
}
```

A route can only name stages that depend on the policy stage, and once a stage declares routes, every stage that depends on it must be on exactly one of them. Route names are lowercase letters, digits and `-`. `default_route` is the route an `approve` takes, and must be one of the routes. A script can therefore only choose between paths the pipeline already contains: it never names a stage, environment or destination.

The stage is **shadow only**. When its dependencies succeed it succeeds at once, like a wait of zero seconds, and every stage after it runs exactly as if it were not there. After that pass, Forest runs its policies once and records the decision and the route it would have taken: the route a policy chose, `default_route` for an approve, and none for "require a person" or deny. A deny does not stop the pipeline. `mode: "enforce"` is refused when the pipeline is created or updated.

The policies judge the release's facts and the redacted plan of the **most recent plan stage before the policy stage**: of the plan stages it depends on, directly or through other stages, the one that finished last, one evaluation per destination of that stage. A plan stage on a parallel branch does not count. With no plan stage before it, the policies run once with no plan. `forest release show` prints the decision under the stage:

```text
  ✓ decide: policy(...) [SUCCEEDED]
    policy stage (shadow): would route via-staging — only container images change [route-by-change@v2 sha256:4f1c2a9b]
```

Enforcing the decision comes later and needs a sign-off: a route not taken would mark its stages `SKIPPED`, a stage after several routes would choose `"join": "any"`, "require a person" would park the stage for `release approve`, and a deny would fail it.

## Starting a pipeline

- **From an annotation (preferred):** a trigger with `--use-pipeline` ([triggers](triggers.md)), for example `--branch '^main$' --source-type '^ci$' --use-pipeline`. CI then only annotates: `forest release prepare` + `forest release annotate --source-type ci`, or `forest release create --source-type ci` without a target.
- **Explicitly:** `forest release release <slug> -e <env> --pipeline` or `forest release create -e <env> --pipeline`.

The no-target `create` shorthand is in v0.3.17 and newer. On released v0.3.16 use `prepare` + `annotate`; `create` requires an environment and skips triggers. Check `create --help`, not a local build's version string.

Either way the **whole pipeline** runs: `-e` and the trigger's environments do not limit which stages run. When a project has several pipelines, the first enabled one by name is used.

## CLI commands

```bash
forest project pipeline create -o <org> -p <project> --name <name> --stages-json '<json>' | --stages-file <path>
forest project pipeline list   -o <org> -p <project>
forest project pipeline update -o <org> -p <project> --name <name> --stages-json '<json>'
forest project pipeline delete -o <org> -p <project> --name <name>
```
