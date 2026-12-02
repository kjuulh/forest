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

## References in destination metadata

A metadata **value** `secret://<organisation>/<name>` refers to a secret; the key is unchanged:

```bash
forest destination update -o acme --name prod-infra --metadata forest_token=secret://acme/forest-runs-token
```

- Only the destination's own organisation: a reference to another organisation is refused on create/update and at release.
- Resolved on the server for each release (purpose `release:<id>/destination:<name>`, visible in the secret's audit log): before the destination runs in-process, and at dispatch for runners, which get the value in the job payload and never call the store. Terraform sees it as `TF_VAR_<key>`; AWS key metadata (`aws_access_key_id`, `aws_secret_access_key`) may be references too.
- A missing secret, a server without a secret store, or a malformed reference fails the release **before Terraform starts**; the error names the key and the secret.
- Resolved values are shown as `***` in release logs, plan output and errors.
- A reference is only a name: `destination list` shows it even under a sensitive key, and it belongs in Terraform's `metadata`, not `sensitive_metadata`.
- Rotation: `forest secret set` the new value; the next release uses it. No destination change.

## Moving existing sensitive metadata

1. `forest destination list -o <org>` to find hidden (`••••••••`) keys.
2. `forest destination metadata move-to-secret -o <org> --name <dest> --key <key> --secret <name>` (Admin). It prints the reference.
3. The old plaintext stays in the destination's event history. **Rotate the credential at its provider**, then `forest secret set <name>` with the new value.
4. If Terraform manages the destination, move the key from `sensitive_metadata` to `metadata = { <key> = "secret://<org>/<name>" }` before the next apply, or the apply writes the raw value back.

Guides: `apps/forest/docs/docs/guides/move-destination-secrets.md`, reference `apps/forest/docs/docs/reference/organisation-secrets.md`.
