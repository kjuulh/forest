---
type: Decision
title: Secret use policies, versions and metadata
description: A secret may carry an allow-list of destination, environment, project and integration selectors checked on every resolve; versions can be disabled with no fallback; references may select one JSON field; settings are events, values never are.
resource: https://github.com/understory-io/forest/blob/main/apps/forest/crates/forest-server/src/secrets.rs
tags: [secrets, policy, rotation, destinations, integrations]
status: stable
generated: { by: claude-code/claude-opus-5-5, at: 2026-12-03T02:00:00Z }
---

Kasper, 2 December 2026: "really build out the secret storage". Phase 1 ([Org secret store](/decisions/org-secret-store.md)) let any destination or integration in an organisation use any of its secrets, with no way to revoke a leaked version, no rotation reminder, and a reference that named only a whole value.

## Decision

- **Use policy.** Each secret has an optional list of selectors: `destination:<name>`, `environment:<name>`, `project:<name>`, `integration:<id>`. `*` matches any run of characters but `/` (destination names such as `flux-dev/home/001` use it as a separator) and `**` matches any run. A use is allowed when any selector matches.
  - The policy limits which destinations (and environments, projects, integrations) may **resolve** the secret. Those names are ones members choose, so a member could otherwise create `prod-anything` to match `destination:prod-*`. Therefore creating or updating a destination whose metadata, after the change, refers to a secret with a non-empty policy requires an organisation **admin**. That covers every metadata and sensitive-key change, so a member can't merge in a new `git_url` while the reference stays. Members keep full use of secrets without a policy. A reference that existed before the policy was set stays; "used by" shows it. An empty list allows any use within the organisation, so every secret set before this keeps working.
  - Checked in `SecretStore::resolve`, before the value is decrypted, against the use's structured context (`SecretUse`): the scheduler and drift checks pass destination, environment and project; `ResolveSecret` passes the integration (`integration_id`, or the `integration:<id>/` prefix of the purpose that older Forage sends).
  - A field the caller does not know matches no selector of its kind, so a use cannot qualify by omission. A stored selector that no longer parses denies every use.
  - A refused use fails closed (`PermissionDenied`; for a release, before the destination starts) with an error naming the secret, the use and the policy, and is audited as a `denied` org event, like `resolved`, never with the value.
  - Only organisation admins set it. Deleting a secret clears it. A change can name the policy the caller last read (`expected_use_policy`) and is then refused if the policy moved, so a stale form cannot widen a policy narrowed meanwhile. Forage always does this, and sends the policy only when it was edited. The Terraform provider manages the policy only when `use_policy` is in the configuration.
- **Metadata.** An optional description (one line, at most 1024 characters) and rotation interval (1–3650 days). A secret is *rotation due* when its value was last set longer ago than the interval; computed at read time, not stored.
- **Versions.** Projection writes are guarded by stream version, and a `version_disabled` event upserts its version row, so a version the read model missed (for example, before the backfill) is still recorded as disabled. Only the latest version holds a value (`org_secret_values` keeps one row per secret, as before), so older versions are metadata: who set each and when. `DisableSecretVersion` is permanent. A disabled version never resolves, and if it is the latest every resolve fails (`FailedPrecondition`) until a new value is set: Forest never falls back to an older value, which may be the leaked one.
- **`#key` selector.** `secret://<org>/<name>#<key>` resolves one top-level string field of a JSON-object value. A missing key, a non-object value or a non-string field fails closed; the error never contains the value. Only the selected field reaches the destination and is masked.
- **"Used by".** `ListSecrets`/`GetSecret` return the destinations whose metadata refers to each secret, with the metadata key. forest-server cannot see Forage's database, so Forage adds the event-sink integrations that name the secret as their credential on its Secrets page.
- **Raw-credential warning.** Creating or updating a destination with a raw value under a key whose name looks like a credential returns a warning (`warnings` on the response) suggesting `move-to-secret`. It warns and never refuses; refusing is a later step of the migration.
- **Persistence.** New events on the `forest-org-secret` stream: `metadata_updated`, `policy_set` and `version_disabled`. They hold settings and version numbers, never values or key material. `org_secrets` gains `description`, `rotate_after_days` and `policy`; `org_secret_versions` is a new read model (current incarnation only) backfilled from existing `set` events. `SetSecret` may carry settings, applied in the same commit as the value, so a new secret is never usable before its policy is in place.

## Considered

- **Keeping every version's ciphertext to allow `@version` pins or rollback.** Rejected for now: no caller needs a pinned version, and destroying old ciphertext on replace is what lets a rotation actually retire a value.
- **Deny-by-default for secrets with no policy.** Rejected: it would break every live secret on deploy. An organisation narrows each secret deliberately.
- **Policy in the purpose string only.** Rejected: matching on free text is easy to spoof by accident and hard to evolve; the purpose stays an audit label and the policy reads structured fields.

## Consequences

- A use policy says which destinations may resolve a secret, not what their artifacts do with it. Whoever may release to a permitted destination controls the code it runs, so release permissions, triggers and approvals remain that boundary.

- Narrowing a policy can fail the next release of a destination that uses the secret; "used by" exists so admins see that first.
- Forage's service account can still resolve any secret of an organisation for an integration it names; a policy limited to `integration:<id>` stops a different integration from using it.
- Older forest-server cannot read the new event types, so after any secret has settings or a disabled version, rolling back breaks setting, deleting and re-sealing that secret. Roll forward instead.
