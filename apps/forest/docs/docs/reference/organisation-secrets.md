# Organisation Secrets Reference

forest-server after v0.3.19. Background: [Organisation Secrets](../concepts/organisation-secrets.md).

## Names and values

| | Rule |
|---|---|
| Name | 1–128 characters of `A-Z`, `a-z`, `0-9`, `-`, `_`, `.`; unique per organisation |
| Value | UTF-8, 1 byte to 64 KiB |
| Version | Starts at 1, increments on every replace |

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

## Audit events

Org events with `resource_type = secret` and `resource_id = <name>`:

| `action` | `metadata` |
|---|---|
| `set` | `name`, `version`, `by` |
| `deleted` | `name`, `version`, `by` |
| `resolved` | `name`, `version`, `purpose` |
| `resealed` | `name`, `version`, `key_provider`, `key_ref` |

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
