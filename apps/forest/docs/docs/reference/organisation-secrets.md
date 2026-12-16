# Organisation Secrets Reference

forest-server since v0.3.20. Descriptions, rotation intervals, use policies, versions, `#key` selectors, "used by" and raw-credential warnings are since v0.3.21 (detect: `forest secret --help` lists `policy`). Background: [Organisation Secrets](../concepts/organisation-secrets.md).

## Names and values

| | Rule |
|---|---|
| Name | 1–128 characters of `A-Z`, `a-z`, `0-9`, `-`, `_`, `.`; unique per organisation |
| Value | UTF-8, 1 byte to 64 KiB |
| Version | Starts at 1, increments on every replace |
| Description | Up to 1024 characters on one line; shown to members (since v0.3.21) |
| Rotation interval | 1 to 3650 days. The secret is **rotation due** when its value was last set longer ago than that (since v0.3.21) |

## CLI

All commands take `-o/--organisation` (prompted for when omitted, except `move-to-secret`) and act immediately.

| Command | Caller | Does |
|---|---|---|
| `forest secret set <name> [--from-file <path>]` | admin | Creates or replaces the secret. The value is read from stdin, or from the file; never from an argument. A terminal on stdin is refused. One trailing newline (`\n` or `\r\n`) is dropped. Prints the version and the reference on stderr |
| `forest secret list` | member | One row per secret: `Name`, `Version`, `Updated`, `Updated by`, `Reference`; since v0.3.21 also `Description`, `Rotation` (`every 90d`, or `due (every 90d)`), `Latest disabled`, `Use policy` and `Used by` (`destination:<name> (<key>)`). JSON adds `description`, `rotate_after_days` (null when unset), `rotation_due`, `latest_version_disabled`, `use_policy` and `used_by` (`kind`, `name`, `key`). Honours `--format pretty\|text\|name\|json` |
| `forest secret set <name> [--description <text>] [--rotate-after-days <n>] [--allow <selector>]...` | admin | Since v0.3.21: sets the value and these settings in one change, so a new secret is never usable before its policy applies |
| `forest secret show <name>` | member | One secret, as `list` shows it (since v0.3.21) |
| `forest secret update <name> [--description <text>] [--rotate-after-days <n>]` | admin | Changes settings without touching the value. An empty description and `0` days clear them (since v0.3.21) |
| `forest secret policy <name>` | member | Prints the use policy, one selector per line, or `any use in <org>` (since v0.3.21) |
| `forest secret policy <name> --allow <selector> [--allow ...]` | admin | Replaces the use policy (since v0.3.21) |
| `forest secret policy <name> --allow-any` | admin | Clears the use policy (since v0.3.21) |
| `forest secret versions <name>` | member | `Version`, `Set`, `Set by`, `Disabled`, `Disabled at`, `Disabled by`, newest first (since v0.3.21) |
| `forest secret disable-version <name> <version>` | admin | Disables that version for good. Says so when it was the latest (since v0.3.21) |
| `forest secret delete <name>` | admin | Deletes the secret |
| `forest destination metadata move-to-secret -o <org> --name <destination> --key <key> --secret <name> [--overwrite]` | admin | Calls `MoveDestinationMetadataToSecret`. Refused if the secret already exists, unless `--overwrite`. Prints the reference on stdout and a reminder to rotate on stderr. `--destination` is an alias of `--name` |

`forest secrets` is an alias of `forest secret`.

## Secret references

| | Rule |
|---|---|
| Syntax | A destination metadata **value** `secret://<organisation>/<name>`; the key is unchanged. Since v0.3.21, `secret://<organisation>/<name>#<key>` selects one top-level string field of a secret whose value is a JSON object; `<key>` follows the naming rules |
| Organisation | Must be the destination's own organisation. Create and update refuse another with `InvalidArgument` |
| Name | The secret naming rules above. A value that starts with `secret://` and does not match is refused, never passed on as a literal |
| Visibility | A reference is not sensitive: `GetDestinations`, `forest destination list` and Forage show it even under a sensitive key |
| Resolution | For each release, in-process before the destination runs and for runners at dispatch; for drift checks before the plan. Purpose `release:<release id>/destination:<name>` or `drift:<organisation>/<project>/destination:<name>` |
| Terraform | The resolved value is the `TF_VAR_<key>` variable and is what every metadata reader sees (AWS keys, the AWS profile, flux tokens) |
| Runners | `WorkAssignment.destination.metadata` carries the resolved value; `masked_keys` lists the keys that were references |
| Failure | Missing secret, no key provider, another organisation, malformed; since v0.3.21 also a use outside the secret's policy, a disabled latest version, and a `#key` the value does not have (or a value that is not a JSON object, or a field that is not a string): the release fails before the destination starts. The error names the key and secret, never a value |
| Masking | Each resolved value (with `#key`, the selected field), and each line of a multi-line value of 4+ characters, is replaced with `***` in release logs, plan output, release errors and drift output |
| Raw-value warning | Since v0.3.21, creating or updating a destination with a raw value under a key whose name looks like a credential (last word `secret`, `token`, `password`, `passwd`, `passphrase`, `key`, `apikey`, `credential(s)`, `pat`; or any word `secret`, `password`, `credential(s)` unless the last word is `name`, `id`, `path`, `file`, `arn`, `url`, `ref`, `type`, `version` or `length`) returns a warning suggesting `move-to-secret`. The change still goes through. `forest destination create/update` print it as `warning: …` on stderr; the Terraform provider shows it as a warning diagnostic |

Example errors:

```text
metadata key 'forest_token' refers to secret://acme/forest-runs-token, which does not exist; set it with `forest secret set forest-runs-token -o acme`
metadata key 'forest_token' refers to secret://acme/forest-runs-token, but secret 'forest-runs-token' may not be used by destination:dev, environment:dev, project:api: its use policy allows only destination:prod-*
metadata key 'forest_token' refers to secret://acme/forest-runs-token, but version 3 of secret 'forest-runs-token' is disabled and is its latest version; set a new value to use the secret again
metadata key 'aws_secret_access_key' refers to secret://acme/deployer#secret_key, but it has no field 'secret_key'
```

## Terraform phase credentials

After v0.3.25, `forest/terraform@1` destinations can opt in to split credentials.
Check the deployed server version before setting these keys; older servers
treat them as ordinary metadata. An organisation admin configures them with the
destination's `forest_release_project_id` pin. The embedded executor runs the
destination; remote runners do not receive these credentials.

| Destination metadata | Value |
|---|---|
| `forest_plan_secret`, `forest_apply_secret` | A pair of different, whole `secret://<org>/<name>` references. Each secret is a JSON object with non-empty `access_key_id` and `secret_access_key` strings. They become `AWS_ACCESS_KEY_ID` and `AWS_SECRET_ACCESS_KEY` for their phase. `aws_region`, if set, supplies the region. |
| `forest_plan_role_arns`, `forest_apply_role_arns` | Optional literal JSON maps of account keys to role ARN strings. Each requires that phase's AWS secret. Only the active map becomes `TF_VAR_forest_role_arns`; the OpenTofu root declares that input `ephemeral = true` and uses it only for provider configuration. |
| `aws_plan_role_arn`, `aws_apply_role_arn` | On a server that supports single-account phase roles, supply both literal IAM role ARNs and the AWS secret pair instead of role maps. Only the active ARN becomes `TF_VAR_forest_role_arn`; declare that input `ephemeral = true` and use it only in provider configuration. `aws_account_id`, if set, supplies the literal 12-digit root input, not a credential. |
| `forest_plan_provider_env`, `forest_apply_provider_env` | Optional literal JSON maps from provider environment names to values. A credential is a same-org secret reference; use `#field` for a string in a JSON grant (for example `#api_key`). The selected value is a non-empty string without NUL. A plain setting, such as `ALGOLIA_APP_ID`, is a literal string. The maps may accompany the AWS pair or supply both phases on their own; each phase needs at least one secret. |
| `forest_plan_private_inputs_secret`, `forest_apply_private_inputs_secret` | Optional pair of different whole same-org secret references for destinations that opt in to split credentials or a GitHub source. Each contains a non-empty JSON object keyed by root variable name, with no duplicate members at any level. Set both keys. Declare every bound variable with literal `sensitive = true`, including in overrides. Use `ephemeral = true` when OpenTofu must not persist the input. |
| `forest_preview_private_inputs_secret` | Optional whole same-org reference overriding the plan's private inputs for proposed plans. If omitted, proposed plans use the plan reference. |
| `forest_github_modules_secret` | Optional whole same-org reference to a GitHub App secret: a JSON object with numeric `app_id` and `installation_id` and the PEM `private_key`. With phase credentials, each plan, proposed plan and apply mints an installation token limited to `contents: read` and passes it to `tofu init` only, as a Git `http.https://github.com/.extraHeader` in `GIT_CONFIG_*` (never in a URL or argument); `git@github.com:` and `ssh://git@github.com/` sources are rewritten to HTTPS. The token is masked in logs; the key never reaches OpenTofu. Cannot be combined with `terraform_module_mirror`. The secret's use policy selects the destinations, so one secret can serve several. Public registry modules need no secret. |
| `forest_preview_provider_env` | Optional map overriding the plan's provider environment for proposed plans. It binds the same credential environment names and replaces the plain settings. If omitted, proposed plans use the plan map. AWS uses the plan grant. |

Forest has no list of supported providers: a destination names the environment
its providers read. A name matches `^[A-Z_][A-Z0-9_]*$`, is at most 128
characters and is not one Forest reserves:

| Reserved | Names |
|---|---|
| Prefixes | `AWS_` (the phase AWS secret owns these), `TF_`, `TOFU_`, `FOREST_`, `GITHUB_` (except `GITHUB_APP_*`, for the GitHub provider's App authentication), `GIT_`, `LD_`, `DYLD_`, `XDG_`, `LC_`, `SSL_CERT_` |
| Process | `PATH`, `HOME`, `SHELL`, `USER`, `LOGNAME`, `PWD`, `OLDPWD`, `IFS`, `ENV`, `BASH_ENV`, `_`, `TMPDIR`, `TMP`, `TEMP`, `LANG`, `LANGUAGE`, `TZ`, `TZDIR`, `CI`, `NO_COLOR`, `CHECKPOINT_DISABLE` |
| Network | `HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY`, `NO_PROXY`, `NETRC`, `SSH_AUTH_SOCK`, `SSH_ASKPASS`, `HOSTALIASES`, `LOCALDOMAIN`, `RES_OPTIONS`, `GCONV_PATH` |
| Go runtime | `GODEBUG`, `GOCOVERDIR`, `GOGC`, `GOMAXPROCS`, `GOMEMLIMIT`, `GOTRACEBACK` |

A literal is refused under a name that reads like a credential: `*_TOKEN`,
`*_KEY`, `*_SECRET`, `*_PASSWORD`, `*_CREDENTIALS`, or a word such as
`CERTIFICATE`, `CERT`, `PEM`, `PFX`, `PRIVATE`, `AUTH`, `BEARER`, `JWT`,
`SESSION`, `COOKIE`, `SIGNATURE`, `SAS`, `DSN` or `CONNECTION`. This is a guard
on the name, not a guarantee: Forest cannot tell what a provider treats as
secret. Literals stay in the destination's history and are not masked in logs,
so give anything a provider authenticates with a secret reference.

```json
{"DATADOG_API_KEY": "secret://acme/datadog-plan", "DD_HOST": "https://api.datadoghq.eu"}
```

Every secret needs exactly one use policy selector, `destination:<destination>`
without wildcards. The same reference cannot appear in both phases. Remove
legacy AWS credentials, ordinary secret references and raw sensitive metadata
when opting in. The phase keys and resolved credentials do not become
`TF_VAR_*` inputs; only the selected role ARN or role map does. Private inputs
require upgraded Linux executors. If you declare ephemeral inputs, use an engine
supporting them in saved plans (verified with OpenTofu 1.13.11). A memory-backed
file outside the root holds the active values only while the command runs. Each
staged root must declare the full set of bound variables. Ordinary release
plans and applies discard raw command output when given private inputs.
Proposed plans may report bounded masked errors and publish a masked excerpt.

OpenTofu can persist non-ephemeral sensitive values in saved plans and state.
The saved plan fixes the plan-time value; if the apply grant supplies that
variable, the value must match. Restrict access to plans and state accordingly.
Use ephemeral inputs and write-only resource attributes for values that must
not be persisted. Sensitivity masks ordinary display; it does not encrypt
artifacts or prevent trusted root or provider code from disclosing values.

Private inputs do not isolate jobs from each other. Use this feature only
when all code sharing the executor is trusted with its credentials, including
unmerged code on a shared proposed-plan worker.

Secret names do not grant or restrict access. Keep existing names and set
the exact policy, if needed, with
`forest secret policy <name> --org <org> --allow destination:<destination>`.
Proposed plans
can use plan secrets but cannot reference apply secrets. Give proposed plans
only credentials and inputs safe for the code they run.

Plan and drift use the plan grants. Deploy uses the apply grants and requires
the saved plan for that release and destination; it does not fall back to
re-planning and applying. Reconciliation after an interrupted apply uses the
plan grants. A missing, malformed, disabled or out-of-policy grant fails its
phase. Forest does not verify permissions at the provider or sandbox Terraform
code: issue least-privilege plan credentials and run only trusted artifacts
with apply grants.

## Use policy

Since v0.3.21. A secret's use policy lists who may use it; an empty policy (the default, and every secret set before) allows any destination or integration in the organisation.

| Selector | Matches |
|---|---|
| `destination:<name>` | A release or drift check of that destination |
| `environment:<name>` | A release or drift check of a destination in that environment |
| `project:<name>` | A release or drift check of that project |
| `integration:<id>` | A Forage integration's delivery (`ResolveSecret` with that `integration_id`, or a purpose starting `integration:<id>/`) |

- `*` in the name matches any run of characters except `/` (`destination:prod-*`, `destination:flux-dev/*`); `**` matches any run including `/` (`destination:flux-dev/**`). Names are A-Z, a-z, 0-9, `-`, `_`, `.`, `/` and `*`, at most 128 characters; at most 64 selectors. The server sorts and de-duplicates them.
- A use is allowed when **any** selector matches. A field Forest does not know for a use (a destination's project in an integration delivery, say) matches no selector of its kind.
- Checked on every resolve, before the value is decrypted. A refused use is audited as `denied` and fails closed with `PermissionDenied`, naming the secret, the use and the policy.
- Only an admin changes it. Deleting a secret clears it. `UpdateSecret` may carry `expected_use_policy`, the policy the caller last read: the change is then refused with `Aborted` unless the policy is still that, so a stale form cannot widen a policy someone narrowed meanwhile. Forage sends the policy only when it was edited, with this check.
- **What it limits**: which destinations, environments, projects and integrations may *resolve* the secret. Members can create destinations and environments with any name, so `CreateDestination` and `UpdateDestination` refuse with `PermissionDenied` unless the caller is an organisation **admin** when the destination's metadata *after the change* refers to a secret whose policy is non-empty. That covers any metadata or sensitive-key change to such a destination, including a merge that leaves the reference in place and changes another key (`git_url`, say). A member cannot name a destination to match a policy, or repoint one that already refers to the secret, and so reach it. Deleting a destination and revealing metadata (a reference reveals only its URI) stay open to members.
- **What it does not limit**: what a permitted destination does with the value. A member who may release to that destination controls the artifact it runs (Terraform code, Flux manifests), so release permissions, triggers and approvals remain the boundary there. Set the policy before members' destinations refer to the secret, or check **Used by** after setting it: references made while the policy was empty stay in place.

## Versions

Since v0.3.21. Only the latest version holds a value; older versions are metadata (who set them, when, and whether they were disabled). A delete forgets the versions; a recreated secret lists only its new ones.

- `DisableSecretVersion` is the emergency revoke and cannot be undone. A disabled version never resolves.
- When the **latest** version is disabled, every resolve fails with `FailedPrecondition` until a new value is set. Forest never falls back to an older version.
- Disabling an already disabled version changes nothing.

## `forest.v1.SecretService`

| RPC | Caller | Returns |
|---|---|---|
| `SetSecret(organisation, name, value, [description], [rotate_after_days], [use_policy])` | Organisation **admin** | Metadata. Creates or replaces the secret; the optional settings (since v0.3.21) are applied in the same change |
| `ListSecrets(organisation)` | Organisation member | Names, versions, `created_at`, `updated_at` (when the value was last set), `updated_by`; since v0.3.21 also `description`, `rotate_after_days` (0 when unset), `rotation_due`, `use_policy`, `used_by` and `latest_version_disabled`. Never values |
| `GetSecret(organisation, name)` | Organisation member | One secret, as `ListSecrets` (since v0.3.21) |
| `UpdateSecret(organisation, name, [description], [rotate_after_days], [use_policy])` | Organisation **admin** | Changes the settings that are present; `rotate_after_days = 0` and an empty `description` clear them, a present empty `use_policy` allows any use. Changing nothing records nothing (since v0.3.21) |
| `ListSecretVersions(organisation, name)` | Organisation member | `version`, `set_at`, `set_by`, `disabled`, `disabled_at`, `disabled_by`, newest first (since v0.3.21) |
| `DisableSecretVersion(organisation, name, version)` | Organisation **admin** | Nothing (since v0.3.21) |
| `DeleteSecret(organisation, name)` | Organisation **admin** | Nothing |
| `ResolveSecret(organisation, name, purpose, [integration_id])` | Forest's **service account** only | The value and its version; `purpose` is required. `integration_id` (since v0.3.21) is checked against `integration:` selectors |

`used_by` lists destinations whose metadata refers to the secret (`kind = "destination"`, `name`, metadata `key`). forest-server cannot see Forage's integrations; the Forage Secrets page adds the event-sink integrations that send each secret.

| Status | When |
|---|---|
| `PermissionDenied` | Wrong role, another organisation, or `ResolveSecret` from anyone but the service account |
| `PermissionDenied` (resolve) | The use is outside the secret's use policy |
| `InvalidArgument` | Bad name, empty or oversized value, missing purpose, bad description, interval or selector |
| `NotFound` | No such secret, or no such version to disable |
| `FailedPrecondition` | The server has no key provider configured, or the latest version is disabled |
| `Aborted` | The secret changed while the request ran; retry it |
| `Internal` | A stored value failed authentication (altered, moved, or sealed with another key); the message never includes values |

## `forest.v1.DestinationService/MoveDestinationMetadataToSecret`

| Field | |
|---|---|
| `organisation`, `name`, `key` | The destination and the metadata key to move |
| `secret` | The secret to create |
| `overwrite` | Replace the secret if it already exists. Without it, an existing secret is refused |
| Returns `reference`, `secret_version` | The value now stored under `key`, and the secret's new version |

Caller: organisation **admin**. The server reads the stored value, sets it as the secret (`set` audit event), then replaces the metadata value with the reference through a normal metadata update and records a `destination` org event `metadata_moved_to_secret` (`key`, `secret`). The value is never returned.

| Status | When |
|---|---|
| `PermissionDenied` | Not an admin of the organisation |
| `InvalidArgument` | Missing field, or a bad secret name |
| `NotFound` | No such destination or key |
| `FailedPrecondition` | The secret already exists and `overwrite` is not set; the key already holds a reference or is empty; or the server has no key provider |

The old value stays in the destination's event history.

## Audit events

Org events with `resource_type = secret` and `resource_id = <name>`:

| `action` | `metadata` |
|---|---|
| `set` | `name`, `version`, `by` |
| `deleted` | `name`, `version`, `by` |
| `resolved` | `name`, `version`, `purpose`; since v0.3.21 `used_by` (for example `destination:prod, environment:production, project:api`) |
| `denied` | `name`, `version`, `purpose`, `used_by`, `reason` (since v0.3.21) |
| `resealed` | `name`, `version`, `key_provider`, `key_ref` |
| `metadata_updated` | `name`, `description`, `rotate_after_days`, `by` (since v0.3.21) |
| `policy_set` | `name`, `policy` (comma-separated), `by` (since v0.3.21) |
| `version_disabled` | `name`, `version`, `by` (since v0.3.21) |

A release's resolves have purpose `release:<release id>/destination:<name>`.

## Server configuration

Set exactly one of the two key variables; with neither, the store is off.

| Variable | Value |
|---|---|
| `FOREST_SECRETS_KMS_KEY_ID` | AWS KMS key ID, ARN or alias. Forest calls `kms:Encrypt`/`kms:Decrypt` with encryption context `forest:organisation` and `forest:secret`, using the default AWS credential chain (its ECS task role) and region (`AWS_REGION`) |
| `FOREST_SECRETS_MASTER_KEY` | Base64 of exactly 32 random bytes, for servers without KMS. Generate with `openssl rand -base64 32` and keep it in the operator's secret store |
| `FOREST_SECRETS_DATA_KEY_MAX_AGE_DAYS` | Days after which a secret is re-sealed under a fresh data key and the current key material. Default 90, minimum 1. Checked hourly |

Losing the key loses every secret. Values sealed under one provider are not readable under another: switching providers means setting each secret again.

## Rotation commands

| Command | Does |
|---|---|
| `forest-server admin reseal-secrets` | Re-seals every secret now under fresh data keys and the configured key |
| `forest-server admin reseal-secrets --older-than-days 30` | Only secrets whose data key is at least 30 days old |
| `aws kms rotate-key-on-demand --key-id <key>` | New KMS key material immediately (AWS), followed by a re-seal |

Re-sealing keeps each secret's value and version. A secret whose data key cannot be unwrapped (for example, sealed by a local master key the server no longer has) is logged and retried a day later, without holding back the rest. `admin reseal-secrets` needs the same `DATABASE_URL`, `FOREST_SECRETS_*` and AWS environment as the server. Procedures: [Operate organisation secrets](../guides/operate-organisation-secrets.md).

## Storage

The lifecycle is a mire event stream (category `forest-org-secret`, id `<organisation>/<name>`) with `set`, `resealed` and `deleted` events, and since v0.3.21 `metadata_updated`, `policy_set` and `version_disabled`. Events carry the version, actor, time, key reference and settings, and never the value or key material.

| Table | Holds |
|---|---|
| `org_secrets` | The read model: name, version, status, created and updated time, `updated_by`; since v0.3.21 `description`, `rotate_after_days` and `policy` |
| `org_secret_versions` | Since v0.3.21: one row per version of the current secret, with `set_at`, `set_by`, `disabled_at`, `disabled_by` |
| `org_secret_values` | The sealed value: version, key provider (`kms` or `local`), key reference (the KMS key ARN, or a fingerprint of the local master key), wrapped data key, nonce, AES-256-GCM ciphertext, `sealed_at` and `reseal_retry_at`. A re-seal overwrites the row; a delete removes it |

The value's additional authenticated data is a length-prefixed encoding of organisation, name and version. The data key's binding, and the KMS encryption context, are organisation and name. Versions keep counting after a delete, so a binding is never reused.
