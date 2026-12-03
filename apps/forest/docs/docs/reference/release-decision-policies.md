# Release Decision Policies Reference

After v0.3.21 (detect: `forest --help` lists `policy`). Policies are stored and tested, and a plan stage's `approval_policies` evaluate them in shadow mode: recorded, never acted on. Background: [Policies](../concepts/policies.md#release-decision-policies). These are not the guardrails of `forest project policy`.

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

### What is recorded

One event stream per release intent and stage (`forest-policy-decision`, written once):

| Event | Fields |
|---|---|
| `policy_evaluated` | one per policy per release: `intent_id`, `stage_id`, `release_id`, `destination`, `policy`, `version` and `hash` (unset when the policy could not be loaded), `input_digest` (sha256 of the `release` constant), `outcome`, `route`, `reason`, `error`, `log` (`print` output), `mode: shadow`, `enforced: false`, `duration_ms`, `at` |
| `policy_decided` | one: `intent_id`, `stage_id`, the combined `outcome`, `route` and `reason`, `mode: shadow`, `enforced: false`, `at` |

`forest release show` prints `policy (shadow): would <approve|require a person|deny> — <reason> [<policy>@v<n> sha256:<8 hex>, ...]` under the plan stage, and with `-v` one line per policy and destination. `--format json` adds a `policy` object to the stage. `GetPlanOutput` returns it as `policy_decision`, unset when the stage has no decision or the decision cannot be read.

## API

`forest.v1.PolicyScriptService`:

| RPC | Caller | |
|---|---|---|
| `PublishPolicyScript(organisation, name, script)` | admin | Returns `version`, `hash` and `published` (false when nothing changed) |
| `RetirePolicyScript(organisation, name)` | admin | Returns the policy. `NotFound` when it was never published |
| `ListPolicyScripts(organisation)` | member | The latest version of each policy, without its script |
| `GetPolicyScript(organisation, name, optional version)` | member | The policy and one version with its script. `NotFound` for an unknown name or version |

A caller outside the organisation gets `PermissionDenied`. Publish and retire need a human organisation admin or a service account: a member who is not an admin, and any app token (members can mint those), get `PermissionDenied`. A policy holds at most 200 versions; publish beyond that under a new name and retire the old one.
