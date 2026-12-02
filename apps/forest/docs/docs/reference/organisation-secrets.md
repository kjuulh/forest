# Organisation Secrets Reference

forest-server since v0.3.20. Background: [Organisation Secrets](../concepts/organisation-secrets.md).

## Names and values

| | Rule |
|---|---|
| Name | 1–128 characters of `A-Z`, `a-z`, `0-9`, `-`, `_`, `.`; unique per organisation |
| Value | UTF-8, 1 byte to 64 KiB |
| Version | Starts at 1, increments on every replace |

## CLI

All commands take `-o/--organisation` (prompted for when omitted, except `move-to-secret`) and act immediately.

| Command | Caller | Does |
|---|---|---|
| `forest secret set <name> [--from-file <path>]` | admin | Creates or replaces the secret. The value is read from stdin, or from the file; never from an argument. A terminal on stdin is refused. One trailing newline (`\n` or `\r\n`) is dropped. Prints the version and the reference on stderr |
| `forest secret list` | member | One row per secret: `Name`, `Version`, `Updated`, `Updated by`, `Reference`. Honours `--format pretty\|text\|name\|json` |
| `forest secret delete <name>` | admin | Deletes the secret |
| `forest destination metadata move-to-secret -o <org> --name <destination> --key <key> --secret <name> [--overwrite]` | admin | Calls `MoveDestinationMetadataToSecret`. Refused if the secret already exists, unless `--overwrite`. Prints the reference on stdout and a reminder to rotate on stderr. `--destination` is an alias of `--name` |

`forest secrets` is an alias of `forest secret`.

## Secret references

| | Rule |
|---|---|
| Syntax | A destination metadata **value** `secret://<organisation>/<name>`; the key is unchanged |
| Organisation | Must be the destination's own organisation. Create and update refuse another with `InvalidArgument` |
| Name | The secret naming rules above. A value that starts with `secret://` and does not match is refused, never passed on as a literal |
| Visibility | A reference is not sensitive: `GetDestinations`, `forest destination list` and Forage show it even under a sensitive key |
| Resolution | For each release, in-process before the destination runs and for runners at dispatch; for drift checks before the plan. Purpose `release:<release id>/destination:<name>` or `drift:<organisation>/<project>/destination:<name>` |
| Terraform | The resolved value is the `TF_VAR_<key>` variable and is what every metadata reader sees (AWS keys, the AWS profile, flux tokens) |
| Runners | `WorkAssignment.destination.metadata` carries the resolved value; `masked_keys` lists the keys that were references |
| Failure | Missing secret, no key provider, another organisation, malformed: the release fails before the destination starts. The error names the key and secret, never a value |
| Masking | Each resolved value, and each line of a multi-line value of 4+ characters, is replaced with `***` in release logs, plan output, release errors and drift output |

Example error:

```text
metadata key 'forest_token' refers to secret://acme/forest-runs-token, which does not exist; set it with `forest secret set forest-runs-token -o acme`
```

## `forest.v1.SecretService`

| RPC | Caller | Returns |
|---|---|---|
| `SetSecret(organisation, name, value)` | Organisation **admin** | Metadata. Creates or replaces the secret |
| `ListSecrets(organisation)` | Organisation member | Names, versions, `created_at`, `updated_at`, `updated_by`; never values |
| `DeleteSecret(organisation, name)` | Organisation **admin** | Nothing |
| `ResolveSecret(organisation, name, purpose)` | Forest's **service account** only | The value and its version; `purpose` is required |

| Status | When |
|---|---|
| `PermissionDenied` | Wrong role, another organisation, or `ResolveSecret` from anyone but the service account |
| `InvalidArgument` | Bad name, empty or oversized value, missing purpose |
| `NotFound` | No such secret |
| `FailedPrecondition` | The server has no key provider configured |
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
| `resolved` | `name`, `version`, `purpose` |
| `resealed` | `name`, `version`, `key_provider`, `key_ref` |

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

The lifecycle is a mire event stream (category `forest-org-secret`, id `<organisation>/<name>`) with `set`, `resealed` and `deleted` events. Events carry the version, actor, time and key reference, and never the value or key material.

| Table | Holds |
|---|---|
| `org_secrets` | The read model: name, version, status, created and updated time, `updated_by` |
| `org_secret_values` | The sealed value: version, key provider (`kms` or `local`), key reference (the KMS key ARN, or a fingerprint of the local master key), wrapped data key, nonce, AES-256-GCM ciphertext, `sealed_at` and `reseal_retry_at`. A re-seal overwrites the row; a delete removes it |

The value's additional authenticated data is a length-prefixed encoding of organisation, name and version. The data key's binding, and the KMS encryption context, are organisation and name. Versions keep counting after a delete, so a binding is never reused.
