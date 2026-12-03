---
type: Decision
title: Org secret store
description: Each organisation keeps write-only secrets in Forest, sealed with per-version data keys wrapped by KMS, and resolved only by Forest's own service account.
resource: https://github.com/understory-io/forest/blob/main/apps/forest/crates/forest-server/src/secrets.rs
tags: [secrets, encryption, kms, integrations]
status: stable
generated: { by: claude-code/claude-opus-5-5, at: 2026-12-02T22:00:00Z }
sources:
  - id: kms-context
    title: AWS KMS encryption context
    resource: https://docs.aws.amazon.com/kms/latest/developerguide/encrypt_context.html
  - id: envelope
    title: AWS KMS envelope encryption
    resource: https://docs.aws.amazon.com/kms/latest/developerguide/kms-cryptography.html#enveloping
---

**Forest has its own organisation secrets, like GitHub Actions secrets. An org admin adds a value once in the Forest UI and can replace or delete it, but nobody can read it back. Forest uses a value only at the moment of use, through its own service account, and records every use.**

## Context

Kasper (2 Dec 2026) wanted secrets built into the product, rather than integrations pointing at an operator's AWS Secrets Manager secret. The first user is the Dash0 deployment-marker sink ([Integration events](/decisions/integration-events.md)).

Destination credentials have the same problem today, and this store is where they should move:
- they are plaintext in the append-only destination events;
- any Member can reveal any metadata value;
- Terraform gets every key as `TF_VAR_*`.

## Decision

- **Model.** A secret is `(organisation, name)`, versioned, holding a UTF-8 value of at most 64 KiB. A name is 1–128 characters of `A-Z a-z 0-9 - _ .`. Deleting an organisation deletes its secrets.
- **Access.**

  | Who | May |
  |---|---|
  | Org admins | Set and delete secrets, change settings and use policy, disable versions |
  | Members | List names, versions, who last changed each, settings, use policy and which destinations use each |
  | Forest's service account (Forage) | Call `ResolveSecret`, the only RPC that returns a value |
  | forest-server's release scheduler | Resolve a destination's `secret://` references for a release, in-process |

  No user-facing RPC returns a value. Each resolve carries a purpose, such as `integration:<id>/delivery:<id>`.
- **Encryption (envelope)**[^envelope]. Every `SetSecret` does the following:
  1. Draws a fresh 256-bit data key from the OS CSPRNG.
  2. Seals the value with AES-256-GCM under a random 96-bit nonce. The additional authenticated data is a length-prefixed encoding of organisation, name and version, so a row copied to another organisation, name or version fails authentication.
  3. Wraps the data key with the configured provider:
     - **AWS KMS** (`FOREST_SECRETS_KMS_KEY_ID`), the default for deployed Forest. `Encrypt`/`Decrypt` carry the encryption context `{forest:organisation, forest:secret}`[^kms-context], which the key policy requires and CloudTrail records.
     - **A local master key** (`FOREST_SECRETS_MASTER_KEY`, exactly 32 bytes of base64) for servers without KMS. The data key is AES-256-GCM-wrapped, bound to organisation and name. The row stores a fingerprint of the master key, so the wrong key is reported as such.

     The data-key binding and the KMS context are organisation and name; the version is bound by the value's additional authenticated data.

  Plaintext values and data keys are held in zeroizing buffers inside forest-server. Copies inside tonic's response buffers and the AWS SDK's request types are not zeroized.
- **Storage ([Persistence](/architecture/persistence.md)).** The lifecycle is a `forest-org-secret` mire aggregate with stream id `{org}/{name}`. Its events are `set`, `resealed` and `deleted`, carrying version, actor, time and key reference, and **never** the value or key material.
  - The sealed value (nonce, ciphertext, wrapped data key, provider, key reference) lives in `org_secret_values`. That is an ordinary table written in the same transaction, which a re-seal overwrites and a delete removes, so old ciphertext does not live on in the append-only log.
  - `org_secrets` is the read model guarded by stream version.
  - Versions keep counting across delete and recreate, so a value's binding is never reused.
  - KMS calls happen before the transaction opens. A racing writer is rejected (`Aborted`), not silently merged.
- **Off by default.** Without a key provider, the store refuses every call (`FailedPrecondition`). There is no built-in fallback key. Setting both providers fails startup.
- **Audit.** Set, re-seal, delete and resolve each write an org event (`resource_type = secret`) holding the name, version, actor or purpose, and never the value. Resolves are audited there rather than as aggregate events, so the stream stays bounded.
- **Infrastructure (Understory)** — not established here; it lives in infrastructure-platform (`forest-secrets.tf`, understory-io/infrastructure-platform#250). A dedicated customer-managed key:
  - 90-day material rotation, a 30-day deletion window and `prevent_destroy`;
  - only forest's task role may encrypt or decrypt with it, and only with a Forest secret's encryption context;
  - the account root may administer it without `kms:CreateGrant`. `PutKeyPolicy` remains, and is the escalation path to alert on.

## Rotation and compromise

**Two rotations run automatically**, and a third is the owner's job:

| Layer | How it rotates | Default |
|---|---|---|
| KMS key material (key-encryption key) | KMS automatic rotation (`rotation_period_in_days`). Old material stays available for decryption only | 90 days |
| Data keys (one per secret) | `SecretRotator` re-seals every secret whose data key is older than `FOREST_SECRETS_DATA_KEY_MAX_AGE_DAYS`. It draws a fresh data key, re-encrypts, and wraps with the current KMS material. A secret that fails is retried a day later, so it cannot hold back the rest. Audited as `resealed` | 90 days |
| The value itself | The organisation replaces it after rotating it at the provider. A new version is sealed under a new data key | Owner's policy |

`forest-server admin reseal-secrets [--older-than-days N]` forces re-sealing on demand. Re-sealing across KMS keys works when Forest may use both keys, because each row records the key that wrapped it. A local master key cannot be re-sealed onto KMS in place: set those secrets again.

**What each kind of compromise exposes** (the "someone got into our internal records" case):

| Attacker has | Exposed | Why |
|---|---|---|
| A database dump, backup or replica | Nothing | Values are AES-256-GCM ciphertext; data keys are KMS-wrapped |
| The database plus write access | Nothing; they can break, not read | A moved or altered row fails authentication |
| Old data keys from a past memory dump | Only the secret versions sealed under them, until the next re-seal | One data key per secret version, replaced every 90 days |
| AWS credentials other than forest's task role | Nothing | The key policy grants `Decrypt` only to forest's task role, with a Forest encryption context. Root may administer the key, but cannot create grants |
| Platform-account admin rights | Possible, by rewriting the key policy | That is visible in CloudTrail. Mitigation (recommended, not built): hold the key in a separate security account, and alert on `PutKeyPolicy` and on denied `Decrypt` |
| A project's Terraform (code its authors control, run by forest-server) | Not the store's keys or data | Terraform inherits only system variables: no `DATABASE_URL`, keys or server AWS identity. It gets forest's task role only when its destination assumes an `aws_role_arn` without keys, or opts in with `aws_credentials = "server"`. That role may call KMS `Decrypt`, but without the database it has no ciphertext to decrypt. Running Terraform under its own role is the next hardening |
| The running Forest process or its task role | Live values | The process must use them. Mitigations: values are decrypted only per resolve, never cached in Forest, and zeroized; every resolve is audited with its purpose; rotate the KMS key on demand, run `reseal-secrets`, and rotate the values at their providers |
| Forage's service token | Values Forage may resolve | Forage resolves only for integrations, and each resolve is audited. Next hardening: Forest checks that the purpose names an integration that uses the secret |

The incident runbook is in the operator guide, [Operate organisation secrets](https://github.com/understory-io/forest/blob/main/apps/forest/docs/docs/guides/operate-organisation-secrets.md).

## Consequences

- Forage's event sinks name one of the organisation's secrets as their credential. Operators no longer wire per-integration secrets.
- Destinations refer to secrets with `secret://<org>/<name>` metadata values, resolved by forest-server per release (in-process, and at dispatch for runners) with purpose `release:<id>/destination:<name>`. So forest-server's scheduler is now a resolver alongside Forage's service account; no user-facing RPC returns a value. Existing sensitive metadata moves into a secret server-side with `MoveDestinationMetadataToSecret` (org admins); the old plaintext stays in the destination's event history, so the credential must be rotated afterwards. Decided in [Destinations refer to org secrets by URI](/decisions/terraform-secret-references.md).
- The CLI manages secrets: `forest secret set|list|delete` (values from stdin or a file, never argv) and `forest destination metadata move-to-secret`.
- Losing the KMS key, or the local master key, loses every secret. There is no escrow.
- Use policies, version disabling, `#key` selectors, descriptions and rotation intervals: [Secret use policies, versions and metadata](/decisions/secret-use-policies.md).
- Not built yet: Vault/OpenBao backends, each landing as its own decision.

[^envelope]: AWS KMS envelope encryption
[^kms-context]: AWS KMS encryption context
