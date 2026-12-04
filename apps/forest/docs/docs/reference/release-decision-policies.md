# Release Decision Policies Reference

After v0.3.21 (detect: `forest --help` lists `policy`). Policies are stored and tested, and a plan stage's `approval_policies` and a `policy` stage evaluate them in shadow mode: recorded, never acted on. Background: [Policies](../concepts/policies.md#release-decision-policies). These are not the guardrails of `forest project policy`.

## Names, versions and limits

| | Rule |
|---|---|
| Name | 1–63 characters of `a-z`, `0-9`, `-`, starting with a letter or digit; unique per organisation |
| Script | Rhai source, at most 32 KiB. It must compile; a script that does not, or is too large, is refused with `InvalidArgument` |
| Version | Starts at 1 and increments on each publish that changes the content. Publishing the latest version's content again publishes nothing and keeps the version |
| Hash | sha256 of the script, lowercase hex |
| Retire | Marks the policy `retired`. Every version stays readable. Publishing again makes it `active` with the next version |

## CLI

The server commands take `-o/--organisation` (prompted for when omitted) and act immediately. `forest policies` is an alias of `forest policy`.

| Command | Caller | Does |
|---|---|---|
| `forest policy publish --name <name> --file <path>` | admin | Compiles and stores the script. Prints `published <name> version <n> (sha256 <hash>)`, or `<name> version <n> already has this content (sha256 <hash>); nothing published`, on stderr |
| `forest policy list` | member | One row per policy: `Name`, `Version` (latest), `Status` (`active` or `retired`), `Published`, `Published by`, `Retired`, `SHA-256`. Honours `--format pretty\|text\|name\|json` |
| `forest policy show --name <name> [--version <n>]` | member | The script of that version (the latest when omitted) on stdout, and `<name> version <n> of <latest> (<status>), published <time> by <who>, sha256 <hash>` on stderr. `--format json` prints one object with `name`, `version`, `latest_version`, `status`, `hash`, `published_at`, `published_by`, `script` |
| `forest policy retire --name <name>` | admin | Retires the policy. Prints `retired <name> at version <n>` |
| `forest policy test <script> --fixtures <dir>` | anyone | Runs locally and never contacts a server. Compiles the script, runs it against each `*.json` file in `<dir>` (sorted by name), prints one line per fixture, and exits non-zero when any fixture fails or the directory has no fixtures |

```bash
forest policy test fixtures/image-only.rhai --fixtures fixtures/image-only
```

```text
PASS added-iam-policy: require_human (the plan changes more than images)
PASS destroy: require_human (the plan deletes resources)
...
PASS lambda-image-uri: approve (only container or function images change)
all 10 fixtures passed
```

A failing fixture prints `FAIL <name>: expected <outcome>, got <outcome> (<reason>)` and the run ends with `<n> of <total> fixtures failed` and exit status 1.

An evaluation error is printed under its fixture as `     error: <message>`, and counts as `require_human`.

## Fixture files

One JSON object per file; the file name without `.json` is the fixture's name.

| Field | |
|---|---|
| `release` | The `release` constant the script sees: `organisation`, `project`, `environment`, `destinations`, `branch`, `commit`, `source_type`, `annotator`, `images` (`component`, `before`, `after`), `plan` (the reduced plan, or `null`), `stage` (`id`, `kind`: `approval` or `stage`), `routes` |
| `terraform_plan` | Optional. Raw `terraform show -json` output. When present it is reduced as the server reduces a plan and replaces `release.plan` |
| `expect` | The outcome the fixture requires: `{"outcome": "approve"}`, `require_human`, `deny`, or `{"outcome": "route", "route": "<name>"}`. Only the outcome is compared, not the reason |

The forest repository ships an `image-only` policy with fixtures in `apps/forest/crates/forest-policy/fixtures/`.

## Plan stage fields

| Field | |
|---|---|
| `approval_policies` | Names of the project organisation's policies, at most 16, each a valid policy name, no duplicates. Unknown names are accepted when the pipeline is saved and count as `require_human` when evaluated |
| `approval_policy_mode` | `shadow` (default). `enforce` is refused with `approval_policy_mode 'enforce' is not available yet`; any other value is refused |

Evaluation happens once per plan stage per release: after all its plans have succeeded, on the next coordinator pass that finds the stage parked or approved, not stale or superseded, and without a decision. A database error while loading the inputs records nothing, and a later pass retries while the release is active; a fault retrying cannot fix (a missing policy version, an unreadable recorded plan, a crash while evaluating) is recorded as `require_human` naming it. A stage whose saved plans are all gone (applied or pruned), and a stage whose destinations save no plans (anything but `forest/terraform@1`), is never decided. A plan rejected before it was decided is never decided either. For each destination's release the `release` constant is built from the release (`stage.kind` is `approval`, `routes` and `images` are empty, `plan` is the reduced plan recorded for the saved plan the deploy would apply, or `null`). Each policy runs with the default limits; results combine per release and then across releases, strictest first. A `destroy` plan stage records `require_human` without running any policy. The stage then parks or auto-approves exactly as without policies. `annotator` is the username or email the annotating caller sent, not a verified identity.

Org presets accept the same fields. The Terraform provider does not yet: its `stages` JSON refuses `approval_policies`, and applying a provider-managed pipeline replaces its stages, dropping policies set with the CLI.

## Policy stage fields

A stage with `"type": "policy"` (after v0.3.21; a server without it refuses the stage with `missing a config`). Checked when a pipeline or org preset is created or updated:

| Field | |
|---|---|
| `policies` | Required. 1 to 16 names of the organisation's policies, each a valid policy name, no duplicates. Unknown names are accepted and count as `require_human` |
| `routes` | Optional. Route name (`a-z`, `0-9`, `-`) to a non-empty list of stages. Each listed stage must exist and have this stage in its `depends_on`, and appear on exactly one route. When `routes` is set, every stage that depends on this stage must be on a route |
| `default_route` | Required when `routes` is set, refused without it. One of the route names: the route an `approve` takes |
| `mode` | `shadow` (default). `enforce` is refused with `stage '<id>': mode 'enforce' is not available yet`; any other value is refused |

At run time, once its dependencies succeed, the stage is `SUCCEEDED` at once and the stages after it run as if it were not there. Its policies run once, after that pass commits, with `stage.kind` `stage` and `routes` the declared route names, sorted. The plan judged is that of the most recent plan stage before it: of the plan stages it depends on directly or transitively, the one with the latest completion time (ties go to the greater stage id). There is one `release` per destination release of that stage, with its `environment`, `destination` and the latest reduced plan recorded for the release (the saved plan may be applied or pruned by then). With no plan stage before it, the policies run once with `environment` and `destinations` empty and `plan` `null`. A database error records nothing and a later pass retries while the release is active; a missing policy, a script error, or a plan stage before it whose release has no readable recorded plan (never recorded, or recorded as unavailable) is a recorded `require_human` naming the fault, so a script never mistakes an unavailable plan for "no plan stage". Unlike a plan stage, a policy stage is decided even when the saved plans are gone, and its plan is not tied to the saved plan's digest (it must be before routing is enforced). The decision records `stage_route`: the route a policy returned, `default_route` for `approve`, unset for `require_human` or `deny`. A route the stage does not declare is `require_human`.

Org presets accept the stage. The Terraform provider and Forage do not yet: their generated stubs predate it. The provider cannot declare one, and Forage shows it, and an `approval_policies` plan stage, as a deploy stage with no environment and without the policies. Saving that pipeline from Forage's editor is refused (`deploy stage '<id>' has no environment`, since every server after v0.3.21 refuses a deploy or plan stage without an environment) instead of silently rewriting the DAG.

**Rolling back.** A server older than this one cannot read a pipeline with a policy stage, nor a decision recorded at one without a plan stage before it. Before rolling the server back below this version, let intents with policy stages finish or cancel them, and remove policy stages from pipelines and presets; otherwise those intents stop advancing (`parse pipeline stages`) and their decisions cannot be shown.

### What is recorded

One event stream per release intent and plan or policy stage (`forest-policy-decision`, written once):

| Event | Fields |
|---|---|
| `policy_evaluated` | one per policy per release: `intent_id`, `stage_id`, `release_id` (absent at a policy stage with no plan stage before it), `destination`, `policy`, `version` and `hash` (unset when the policy could not be loaded), `input_digest` (sha256 of the `release` constant), `outcome`, `route`, `reason`, `error`, `log` (`print` output), `mode: shadow`, `enforced: false`, `duration_ms`, `at` |
| `policy_decided` | one: `intent_id`, `stage_id`, the combined `outcome`, `route` and `reason`, `mode: shadow`, `enforced: false`, at a policy stage `stage_route`, `at` |

`forest release show` prints `policy (shadow): would <approve|require a person|deny> — <reason> [<policy>@v<n> sha256:<8 hex>, ...]` under the plan stage, and `policy stage (shadow): would <route <name>|wait for a person|deny> — <reason> [...]` under a policy stage; with `-v` one line per policy and destination. `--format json` adds a `policy` object to the stage, with `stage_route` for a policy stage. `GetPlanOutput` returns it as `policy_decision` for a plan or policy stage (a policy stage has no plan outputs), unset when the stage has no decision or the decision cannot be read.

## API

`forest.v1.PolicyScriptService`:

| RPC | Caller | |
|---|---|---|
| `PublishPolicyScript(organisation, name, script)` | admin | Returns `version`, `hash` and `published` (false when nothing changed) |
| `RetirePolicyScript(organisation, name)` | admin | Returns the policy. `NotFound` when it was never published |
| `ListPolicyScripts(organisation)` | member | The latest version of each policy, without its script |
| `GetPolicyScript(organisation, name, optional version)` | member | The policy and one version with its script. `NotFound` for an unknown name or version |

A caller outside the organisation gets `PermissionDenied`. Publish and retire need a human organisation admin or a service account: a member who is not an admin, and any app token (members can mint those), get `PermissionDenied`. A policy holds at most 200 versions; publish beyond that under a new name and retire the old one.
