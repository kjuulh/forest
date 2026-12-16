# Organisation secrets and secret references

An organisation's secrets are write-only values kept by Forest: org admins set and delete them, members list names and versions, and nobody can read a value back. Destinations, integrations and Terraform refer to a secret by name; Forest resolves the value at the moment of use and audits every use.

Everything below is **since v0.3.20** (forest-server and CLI). Detect it with `forest secret --help` (the command exists) and `forest destination metadata --help`. On older servers a `secret://` value reaches Terraform as a literal string.

## CLI

All take `-o/--organisation` (prompted for when omitted).

| Command | Does | Who |
|---|---|---|
| `forest secret set <name>` | Creates or replaces a secret; each set is a new version | org Admin |
| `forest secret list` | Name, version, last change, who, and the `secret://` reference. Honours `--format pretty\|text\|name\|json` | member |
| `forest secret delete <name>` | Deletes it; destinations that refer to it fail their next release | org Admin |
| `forest destination metadata move-to-secret --name <dest> --key <key> --secret <name> [--overwrite]` | Moves a stored metadata value into a new secret on the server and replaces it with the reference. An existing secret of that name is refused unless `--overwrite` (never pass it without the user confirming that secret may be replaced). `--destination` is an alias of `--name` | org Admin |

- **A value never goes on the command line.** `set` reads stdin or `--from-file <path>` and refuses a terminal on stdin. One trailing newline is dropped, so `printf '%s' "$TOKEN" | forest secret set runs-token -o acme` and `echo "$TOKEN" | …` store the same value.
- A name is 1-128 characters of `A-Z a-z 0-9 - _ .`.
- `set`, `delete` and `move-to-secret` change shared state immediately; confirm with the user first. Never paste a value into chat, logs, `forest.cue` or metadata.

### Since v0.3.21: settings, policies and versions

Detect: `forest secret --help` lists `policy`, `versions` and `disable-version`.

| Command | Does | Who |
|---|---|---|
| `forest secret set <name> [--description <text>] [--rotate-after-days <n>] [--allow <selector>]...` | Value plus settings in one change | org Admin |
| `forest secret show <name>` | One secret: description, rotation (`due` when the value is older than the interval), use policy, `Used by` (destinations and the metadata key) | member |
| `forest secret update <name> [--description <text>] [--rotate-after-days <n>]` | Settings only; the value and version stay. `""` / `0` clear | org Admin |
| `forest secret policy <name>` | Prints the use policy (`any use in <org>` when empty) | member |
| `forest secret policy <name> --allow <selector>... \| --allow-any` | Replaces or clears the use policy | org Admin |
| `forest secret versions <name>` | Versions newest first, who set each, which are disabled; never values | member |
| `forest secret disable-version <name> <version>` | Emergency revoke, permanent. If it is the latest version every use fails until a new value is set; there is no fallback to an older version | org Admin |

- **Use policy selectors**: `destination:<name>`, `environment:<name>`, `project:<name>`, `integration:<id>`; `*` matches any characters but `/`, `**` any characters (destination names like `flux-dev/home/001`). A use matching any selector is allowed; every other use fails closed and is audited as `denied`. Empty (the default for every existing secret) allows any use in the organisation. Narrowing a policy can break releases of destinations that use the secret: check `Used by` first. Once a secret has a policy, only an org Admin may create or change (any metadata or sensitive key) a destination that refers to it (`PermissionDenied` for members), because members choose destination names and could repoint such a destination.
- `list`/`show` say `Used by` lists destinations only; Forage's Secrets page also shows the event-sink integrations that send the secret.
- `policy --allow`, `update` and `disable-version` change shared state immediately; confirm with the user first.

## References in destination metadata

A metadata **value** `secret://<organisation>/<name>` refers to a secret; the key is unchanged:

```bash
forest destination update -o acme --name prod-infra --metadata forest_token=secret://acme/forest-runs-token
```

- Only the destination's own organisation: a reference to another organisation is refused on create/update and at release.
- Resolved on the server for each release (purpose `release:<id>/destination:<name>`, visible in the secret's audit log): before the destination runs in-process, and at dispatch for runners, which get the value in the job payload and never call the store. Terraform sees it as `TF_VAR_<key>`; AWS key metadata (`aws_access_key_id`, `aws_secret_access_key`) may be references too.
- A missing secret, a server without a secret store, or a malformed reference fails the release **before Terraform starts**; the error names the key and the secret. Since v0.3.21 so do a use outside the secret's policy (the error names the policy and the use: destination, environment, project), a disabled latest version, and a missing `#key`.
- Since v0.3.21, `secret://<org>/<name>#<key>` hands the destination one top-level string field of a JSON-object secret (for example one secret `{"access_key": …, "secret_key": …}` feeding `aws_access_key_id` and `aws_secret_access_key`). Only the selected field is masked and used.
- Since v0.3.21, `forest destination create/update` print `warning: metadata key '<key>' looks like a credential and holds a raw value…` when a raw value sits under a key named like a credential (`*_token`, `*_secret`, `*_password`, `*_key`, …). It is advice, the change is saved; suggest `move-to-secret`.
- Resolved values are shown as `***` in release logs, plan output and errors.
- A reference is only a name: `destination list` shows it even under a sensitive key, and it belongs in Terraform's `metadata`, not `sensitive_metadata`.
- Rotation: `forest secret set` the new value; the next release uses it. No destination change.

### After v0.3.25: split Terraform credentials

Detect by deployed server version (no new CLI flag). On older servers these
keys are ordinary metadata; do not set them until every executor is upgraded.

- For `forest/terraform@1`, set `forest_release_project_id` and distinct
  `forest_plan_secret` / `forest_apply_secret` whole references to JSON
  `{access_key_id, secret_access_key}` secrets. The only allowed use policy is
  `destination:<name>` without wildcards. Only the phase's AWS key pair enters
  the provider environment; there is no ambient AWS credential fallback.
  Phase keys accept any secret whose only policy is `destination:<name>`,
  regardless of its name. Plan and apply must reference different secrets.
- Optional literal JSON maps `forest_plan_role_arns` / `forest_apply_role_arns`
  supply `TF_VAR_forest_role_arns` for that phase only. Single-account roots
  can set both `aws_plan_role_arn` and `aws_apply_role_arn` instead, with
  the AWS secret pair and a server that supports the singular keys. The active
  ARN becomes `TF_VAR_forest_role_arn`; `aws_account_id` may supply a literal
  12-digit root input. The root needs an ephemeral provider-only role input.
  `forest_plan_provider_env` /
  `forest_apply_provider_env` map provider environment names to
  destination-only secret refs (`#field` selects a JSON string), or to a
  literal for a plain setting
  (`{"DATADOG_API_KEY":"secret://acme/dd-plan","DD_HOST":"https://api.datadoghq.eu"}`).
  Forest has no provider list: any `^[A-Z_][A-Z0-9_]*$` name works except the
  reserved ones (`AWS_*`, `TF_*`, `TOFU_*`, `FOREST_*`, `GITHUB_*` except `GITHUB_APP_*` (after v0.3.25), `GIT_*`,
  `LD_*`, `DYLD_*`, `XDG_*`, `LC_*`, `SSL_CERT_*`, `PATH`, `HOME`, `SHELL`,
  `NETRC`, proxies and the rest of the [reserved names](../../../../docs/docs/reference/organisation-secrets.md#terraform-phase-credentials)).
  A literal under a credential-like name (`*_TOKEN`, `*_KEY`, `*_CERTIFICATE`,
  …) is refused. That is a name guard only: literals are stored in history and
  not masked, so anything a provider authenticates with goes in a secret. Each
  phase needs at least one secret; both phases can use these maps without an
  AWS pair. Errors: `'<NAME>' is reserved for Forest and cannot be set as
  provider environment`, `has a name that is not an environment name; …`,
  `maps '<NAME>' to a literal; a credential needs a secret:// reference, and a
  plain setting a non-empty value`.
- On servers that support private inputs, set both `forest_plan_private_inputs_secret`
  and `forest_apply_private_inputs_secret` to distinct whole destination-only refs.
  Each secret is a strict JSON object of root variable names and values. The
  root declares those variables with `ephemeral = true` and `sensitive = true`;
  use write-only resource attributes when a private input must stay out of state.
  Proposed plans use the plan grants by default. `forest_preview_private_inputs_secret`
  and `forest_preview_provider_env` can override the corresponding plan settings.
  Neither can reference an apply secret. Use only credentials and inputs safe
  for the proposed code.
  Upgrade all executors before setting these keys or using `#field` in a provider map.
- Private GitHub modules (after v0.3.25): set `forest_github_modules_secret` to a
  whole same-org ref whose value is `{"app_id": N, "installation_id": N,
  "private_key": "<PEM>"}` and whose use policy lists the destinations. Each
  phase mints a `contents: read` installation token for `tofu init` only (a Git
  auth header for github.com via `GIT_CONFIG_*`; SSH spellings rewritten to
  HTTPS). Requires phase credentials; not combinable with `terraform_module_mirror`.
- Configure as an org admin. Remove legacy AWS credentials, ordinary secret
  refs and sensitive metadata. Plan, drift and interrupted-apply reconciliation
  use only plan grants. Deploy runs in-process, uses only apply grants and
  requires the saved plan; no implicit plan-and-apply fallback. This does not
  sandbox Terraform code. Destinations without the opt-in keep existing behavior.

## Moving existing sensitive metadata

1. `forest destination list -o <org>` to find hidden (`••••••••`) keys.
2. `forest destination metadata move-to-secret -o <org> --name <dest> --key <key> --secret <name>` (Admin). It prints the reference.
3. The old plaintext stays in the destination's event history. **Rotate the credential at its provider**, then `forest secret set <name>` with the new value.
4. If Terraform manages the destination, move the key from `sensitive_metadata` to `metadata = { <key> = "secret://<org>/<name>" }` before the next apply, or the apply writes the raw value back.

Guides: `apps/forest/docs/docs/guides/move-destination-secrets.md`, reference `apps/forest/docs/docs/reference/organisation-secrets.md`.
