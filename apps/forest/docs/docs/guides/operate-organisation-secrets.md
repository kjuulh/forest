# Operate Organisation Secrets

For people running forest-server (after v0.3.19). Organisation admins manage the secrets themselves: see [Manage organisation secrets](organisation-secrets.md). Background: [Organisation Secrets](../concepts/organisation-secrets.md).

## Choose a key provider

Set exactly one; with neither, the store is off and its RPCs answer `FailedPrecondition`.

| Provider | Use when | Set |
|---|---|---|
| AWS KMS | Forest runs in AWS (Understory's deployment) | `FOREST_SECRETS_KMS_KEY_ID` = the key's ARN or alias |
| Local master key | Local development, or a server with no KMS | `FOREST_SECRETS_MASTER_KEY` = base64 of 32 random bytes |

**Losing the key loses every secret.** Nothing escrows it.

### AWS KMS

The key needs:

- **A key policy** that lets forest-server's own role call `kms:Encrypt` and `kms:Decrypt`. Restrict it to the encryption context keys `forest:organisation` and `forest:secret`.
- **No `kms:CreateGrant`** for administrators.
- **Key rotation** enabled. Understory uses 90 days.

forest-server uses the default AWS credential chain, which is its ECS task role, and needs a region (`AWS_REGION`). Understory's key is `alias/<environment>-forest-secrets`, defined in infrastructure-platform `forest-secrets.tf`.

### Local master key (development)

```sh
export FOREST_SECRETS_MASTER_KEY="$(openssl rand -base64 32)"
```

Keep it in your shell or `.env`, never in the repository.

## Check that it is on

At startup forest-server logs one of:

```text
organisation secrets are wrapped with KMS key <key>
organisation secrets are wrapped with a local master key
neither FOREST_SECRETS_KMS_KEY_ID nor FOREST_SECRETS_MASTER_KEY is set; the organisation secret store is off
```

## Rotation

Rotation is automatic. Every hour, forest-server re-seals each secret whose data key is older than `FOREST_SECRETS_DATA_KEY_MAX_AGE_DAYS` (default 90, at least 1). It draws a fresh data key and wraps it with the current key material. Each re-seal appears as a `resealed` organisation event.

A secret that cannot be re-sealed, for example one sealed by a master key the server no longer has, is logged as `could not re-seal secret` and retried a day later. It does not hold back the others.

To re-seal now, run on a host or one-off task with the same `DATABASE_URL`, `FOREST_SECRETS_*` and AWS environment as the server:

```sh
forest-server admin reseal-secrets                       # every secret
forest-server admin reseal-secrets --older-than-days 30  # only older data keys
```

## Switch providers or keys

- **To a new KMS key:**
  1. Let Forest use both keys.
  2. Point `FOREST_SECRETS_KMS_KEY_ID` at the new key.
  3. Run `reseal-secrets`.

  Each secret records which key wrapped it, so the re-seal unwraps with the old key and wraps with the new one.
- **From a local master key to KMS:** this can't be done in place, because the server holds only one provider at a time. Organisation admins set those secrets again after the switch.

## If you suspect a compromise

1. **Rotate the key material now:** `aws kms rotate-key-on-demand --key-id <key>`.
2. **Re-seal everything:** `forest-server admin reseal-secrets`.
3. **Rotate the values at their providers,** for example a new Dash0 token, and have organisation admins replace them on the Secrets page.
4. **Read the audit trail:** organisation events with `resource_type = secret`. Look for `resolved` events with an unexpected `purpose`, and for `set` or `deleted` by unexpected actors.
5. **In CloudTrail,** look for `PutKeyPolicy` on the key, and for `Decrypt` calls from any principal other than forest-server's role.
