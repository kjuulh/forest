# Release Decision Policies Reference

After v0.3.21 (detect: `forest --help` lists `policy`). Policies are stored and tested; **no release is evaluated against them yet**. Background: [Policies](../concepts/policies.md#release-decision-policies). These are not the guardrails of `forest project policy`.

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

## API

`forest.v1.PolicyScriptService`:

| RPC | Caller | |
|---|---|---|
| `PublishPolicyScript(organisation, name, script)` | admin | Returns `version`, `hash` and `published` (false when nothing changed) |
| `RetirePolicyScript(organisation, name)` | admin | Returns the policy. `NotFound` when it was never published |
| `ListPolicyScripts(organisation)` | member | The latest version of each policy, without its script |
| `GetPolicyScript(organisation, name, optional version)` | member | The policy and one version with its script. `NotFound` for an unknown name or version |

A caller outside the organisation gets `PermissionDenied`. Publish and retire need a human organisation admin or a service account: a member who is not an admin, and any app token (members can mint those), get `PermissionDenied`. A policy holds at most 200 versions; publish beyond that under a new name and retire the old one.
