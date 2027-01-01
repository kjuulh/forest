# Operate Organisation Secrets

For people running forest-server (since v0.3.20). Organisation admins manage the secrets themselves: see [Manage organisation secrets](organisation-secrets.md). Background: [Organisation Secrets](../concepts/organisation-secrets.md).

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

### Local master key

```sh
export FOREST_SECRETS_MASTER_KEY="$(openssl rand -base64 32)"
```

For development, keep it in your shell or `.env`, never in the repository. On a real server, give it to forest-server from a secret store (for example a Kubernetes Secret that the Deployment reads through a required `secretKeyRef`), and [back it up](#back-up-and-recover-a-local-master-key) before the first secret is set.

## Check that it is on

At startup forest-server logs one of:

```text
organisation secrets are wrapped with KMS key <key>
organisation secrets are wrapped with a local master key
neither FOREST_SECRETS_KMS_KEY_ID nor FOREST_SECRETS_MASTER_KEY is set; the organisation secret store is off
```

The first two are `INFO` and the last is `WARN`. The server's log filter comes from `RUST_LOG`, so with `RUST_LOG` unset it shows only errors, and none of these lines appear. If you can't raise the level, set a throwaway secret as an organisation admin instead. With no key provider, the store refuses it:

```sh
openssl rand -hex 16 | forest secret set -o <org> store-smoke-test
forest secret delete -o <org> store-smoke-test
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

## Back up and recover a local master key

A local master key exists only where you put it. The database stores, for each secret, the data key wrapped with the master key, plus a fingerprint of the master key (`key_ref = local:<16 hex>`). It never stores the key itself, so a database backup can't bring the key back.

**Back it up** when you create it, before anyone sets a secret:

1. Encrypt the exact value forest-server reads, the base64 text with no trailing newline, to recipients kept away from the server. For example: `age -R recipients.txt -o master-key.age key-file`.
2. Store the ciphertext somewhere that survives losing the server and its secret store.
3. Prove the backup restores by comparing hashes, never values. `age -d -i <identity> master-key.age | sha256sum` must match the hash of the value deployed.

**Recover** after the deployed key is gone (a wiped cluster, a deleted Secret):

1. Decrypt the backup to a private file (mode `600`, in a directory only you can read).
2. Put that exact value back where forest-server reads `FOREST_SECRETS_MASTER_KEY`, and restart it. Don't generate a new key: a different key makes every existing secret unreadable.
3. Check that secrets resolve. Run a release, or a `forest release drift`, through a destination that refers to a secret. A wrong key fails with `secret was sealed with a different master key`.
4. Shred the plaintext file.

Nothing needs re-sealing after a restore. Each secret's data key is still wrapped with the same master key, which is why the restored value must be byte-for-byte the original.

**If the key is lost for good,** every value in the store is lost with it. Secret names, versions, use policies and the destinations' `secret://` references all stay, but no release that uses a secret can get its value: resolution fails, and the rotator logs `could not re-seal secret` every day. To recover:

1. Generate a new key, deploy it, and back it up.
2. Re-issue every credential at its issuer. The old values can't be read back, so issuing new ones is also the safe thing to do.
3. Have organisation admins `forest secret set` each secret again. A new version is sealed with the new key, and releases resolve it again.

**Replacing a key that still works** follows the same path. The server holds one local key at a time, so it can't unwrap with the old key while wrapping with the new one. Every secret must be set again, or the server moved to KMS (see [Switch providers or keys](#switch-providers-or-keys)).

## If you suspect a compromise

1. **Rotate the key material now:** `aws kms rotate-key-on-demand --key-id <key>`.
2. **Re-seal everything:** `forest-server admin reseal-secrets`.
3. **Rotate the values at their providers,** for example a new Dash0 token, and have organisation admins replace them on the Secrets page.
4. **Read the audit trail:** organisation events with `resource_type = secret`. Look for `resolved` events with an unexpected `purpose`, and for `set` or `deleted` by unexpected actors.
5. **In CloudTrail,** look for `PutKeyPolicy` on the key, and for `Decrypt` calls from any principal other than forest-server's role.
