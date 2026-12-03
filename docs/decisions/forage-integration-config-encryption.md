---
type: Decision
title: Forage integration configs are sealed with KMS envelope encryption
description: Forage seals each integration's stored config with AES-256-GCM under a per-row data key wrapped by AWS KMS (or an independent local key without KMS), bound to the integration and organisation; the old XOR key only reads legacy rows for re-sealing and is then retired; Flux git tokens leave the clone URL.
resource: https://github.com/understory-io/forest/blob/main/apps/forage/crates/forage-db/src/config_crypto.rs
tags: [forage, integrations, encryption, kms, secrets, flux]
status: stable
generated: { by: claude-code/claude-opus-5-5, at: 2026-12-03T06:00:00Z }
---

Forage stored integration configs (Slack bot tokens, webhook URLs and signing secrets, custom headers) XOR-ed with a repeating key, and fell back to a key hardcoded in the source when `INTEGRATION_ENCRYPTION_KEY` was unset. XOR with a reused key over predictable JSON is not encryption. Anyone holding one row, a backup or a replica can recover the key stream, and with it `INTEGRATION_ENCRYPTION_KEY` itself. Nothing detects tampering. Flux git tokens were spliced into the clone URL, which git writes into `.git/config`, shows in process listings and prints in errors.

## Decision

- **KMS envelope encryption** when `FORAGE_INTEGRATIONS_KMS_KEY_ID` (a key ARN) is set, as on deployed Forage. Each write draws a fresh 256-bit data key and seals the config with AES-256-GCM. The data key is wrapped with `kms:Encrypt` under encryption context `{forage:organisation, forage:integration}`; the key policy requires exactly these two keys. The row stores `fik1`, the key ARN, the wrapped key, the nonce and the ciphertext. Reads call `kms:Decrypt` with the same context. Forage's task role may only `Encrypt`, `Decrypt` and `DescribeKey` (infrastructure-platform).
- **Without KMS** (local development, self-hosted): `INTEGRATION_CONFIG_KEY`, at least 32 bytes, base64 or raw, passed through HKDF-SHA256. It must be independent of `INTEGRATION_ENCRYPTION_KEY`, and Forage refuses to start if they are equal. Rows store `fil1`, a key fingerprint, the nonce and the ciphertext. A KMS server may also hold this key, to read rows a local key sealed before it moved to KMS.
- **AAD** binds every config to its integration id and organisation, so a row copied elsewhere does not open.
- **No built-in key.** With a database and neither key, Forage refuses to start. `FORAGE_INSECURE_DEV_INTEGRATION_KEY=true` (set by `mise run develop`) substitutes a public development key.
- **`INTEGRATION_ENCRYPTION_KEY` is legacy and read-only.** It opens XOR rows so they can be re-sealed; nothing is sealed or derived from it. On start, Forage re-seals every row not in the current format (XOR rows, or rows a previous provider sealed), guarded by the row's old bytes so a concurrent write wins. It logs `resealed`, `failed` and `legacy_remaining`, never a config.
- **One bad row doesn't hide the rest.** Bulk listings (an organisation's integrations, integrations by type, integrations matching a notification rule) skip an unreadable row with a warning instead of failing. Decode errors never quote a config.
- **Flux.** The runner gives git an HTTPS token as an `Authorization: Basic` extra header through `GIT_CONFIG_COUNT`/`GIT_CONFIG_KEY_n`/`GIT_CONFIG_VALUE_n` in the git child's environment, never in the URL or arguments, and sets `http.followRedirects=initial`. The protection against sending the header elsewhere is curl, which drops custom authorization headers on a redirect to another host, plus git following redirects only on the initial request. The `http.<url>` scope on the key is not relied on: older git matches it loosely. It needs git 2.31 or newer.

## Retiring the legacy key (operator)

1. Deploy with `FORAGE_INTEGRATIONS_KMS_KEY_ID` set and `INTEGRATION_ENCRYPTION_KEY` still set.
2. Check the startup log: `legacy_remaining = 0` (with `failed = 0`) means no XOR row is left.
3. Unset `INTEGRATION_ENCRYPTION_KEY`. A later change deletes the XOR read path (`config_crypto::xor` and `StoredFormat::Legacy`).
4. **Rotate every credential the XOR encoding protected**: Slack bot tokens (reinstall the Slack integration) and webhook signing secrets and header values. Re-sealing hides them from now on, but old rows, backups and replicas still expose them, and with them the legacy key.

## Considered

- **Storing the credentials as Forest org secrets and keeping only references.** That is where integration credentials are heading (event sinks already do it, see [Event sink credentials](/decisions/event-sink-credentials.md)). For Slack and webhook configs it would need the Slack OAuth callback to create org-visible secrets through the service account, a Forest round trip per notification, and a cross-service migration. Envelope encryption fixes the at-rest weakness inside Forage's own store now and leaves that move open.
- **Deriving the new key from `INTEGRATION_ENCRYPTION_KEY`** (this decision's first draft). Rejected: the XOR rows expose that secret, so anything derived from it is exposed too.
- **`GIT_ASKPASS` script for Flux.** It works, but needs a temporary executable file per run. Environment configuration needs no file.

## Consequences

- Losing the KMS key (or `INTEGRATION_CONFIG_KEY` without KMS) loses every integration's stored credentials. There is no re-key command beyond the start-up re-seal between providers.
- Rolling Forage back after the re-seal leaves rows the old XOR code cannot read. Roll forward instead.
- The Flux token is still in the git child's environment, readable by the same Unix user. It is no longer visible to other users or written to disk.
