# Organisation Secrets

Since v0.3.20, each organisation can keep **secrets** in Forest: API tokens and keys that Forest features use on the organisation's behalf, such as an event sink's credential or a destination's deploy token. They work like GitHub Actions secrets:

- **Write-only.** An organisation admin adds a value once and can replace or delete it. Nobody can read it back, admins included. Members see names, versions and who last changed each secret.
- **Used, not handed out.** Only Forest itself reads a value, at the moment a feature needs it, for example when sending a delivery. Each read is recorded with its purpose.
- **Organisation-scoped.** A secret belongs to one organisation and is only used for that organisation's integrations and destinations.

## References instead of values

Everything that needs a secret holds its **name**, never its value. A destination's metadata does this with a URI value, `secret://<organisation>/<name>`:

```text
forest_token = secret://understory/forest-runs-token
```

The key stays the setting it was (here the Terraform variable `forest_token`). Forest resolves the reference for each release, just before it is used:

- A destination that Forest runs itself, such as `forest/terraform@1`, gets the value after the release starts and before Terraform runs; Terraform sees `TF_VAR_forest_token` as before.
- A destination that a runner executes gets the value in the job Forest sends it, as sensitive metadata always was. The runner never talks to the secret store.

Why a reference rather than a hidden value:

- **History holds no secrets.** Destination changes are an append-only history. A raw value written there stays even after it is replaced, until it is moved into a secret; a reference is only a name.
- **One place to rotate.** Many destinations can share a secret. Setting a new version takes effect on each destination's next release.
- **Every use is accounted for.** Each resolve is audited with its purpose, `release:<id>/destination:<name>`, so a secret's audit trail lists the releases that used it.
- **It fails safe.** A missing secret, a reference to another organisation or a server without a secret store fails the release before anything runs, and the error names the secret.

Resolved values are masked as `***` in release logs, plan output and errors. Terraform state holds a value only if the project's own Terraform writes the variable into a resource or output.

Existing sensitive metadata can be moved into a secret without the value leaving the server. The move also replaces the value, and earlier values of that key, in the destination's history. Database backups taken before the move still hold it, so the credential is rotated afterwards. See [Move destination credentials into secrets](../guides/move-destination-secrets.md).

## How values are protected

Forest seals every value before it reaches the database:

1. Each new value gets a fresh, random 256-bit **data key**.
2. The value is encrypted with **AES-256-GCM**. The organisation, secret name and version are bound into the encryption, so a stored value moved anywhere else fails to decrypt.
3. The data key itself is encrypted (**wrapped**) by a key the server operator controls:
   - Deployed Forest uses an **AWS KMS** key that only the Forest service may use, and only for Forest secrets. Every use appears in AWS CloudTrail with the organisation and secret name.
   - Servers without KMS can use a local master key instead.

The database holds only encrypted values and wrapped data keys. If the database leaked without the KMS key, no secret would be exposed.

## Rotation

The keys protecting secrets rotate twice over, automatically:

- Every secret is **re-sealed** by Forest under a fresh data key, every 90 days by default. That also moves it onto the newest KMS key material.
- On Understory's deployment, the **KMS key** itself gets new key material every 90 days (KMS automatic rotation). Other operators configure their own key.

The secret values themselves are yours to rotate. Replace a value after rotating it at the provider (for example, a new Dash0 token), and the next use picks it up.

If anything suggests a compromise, the operator can rotate the KMS key immediately and re-seal every secret at once. Even a full copy of Forest's database exposes no secret without the KMS key, which only the Forest service may use.

## Where values are kept

Each secret's history (who set, replaced or deleted it, and when) is an event stream. The sealed value is deliberately **not** part of that history: it lives in a separate table that a replace or delete overwrites, so an old value can't outlive its deletion in Forest's records.

## Audit

Adding, replacing, deleting and using a secret each produce an organisation event (`resource_type = secret`). The event carries the secret name, its version, who changed it or why it was used, and never the value.

## Who may use a secret

Since v0.3.21, a secret can carry a **use policy**: a list of destinations, environments, projects or integrations allowed to use it. Forest checks it every time it resolves the value, before decrypting it, and refuses anything else. So a reference copied into an unrelated destination, or a dev integration pointed at a prod token, fails closed instead of working. A secret with no policy, like every secret made before, may be used anywhere in its organisation.

The policy limits *use*. It doesn't change who may *manage* the secret (organisation admins) or see its metadata (members).

## Versions and revoking

Every new value is a new version. Only the latest version holds a value; older ones remain as a record of who set them and when. Disabling a version is the emergency revoke: a disabled version never resolves again, and if it is the latest, every use fails until someone sets a new value. Forest deliberately doesn't fall back to the previous version, because the previous value may be the one that leaked, or one the provider has already revoked.

## Limits today

- "Used by" lists destinations and, after v0.3.21, the event sinks that send the secret as their credential (`kind = "event_sink"`).
- A `#key` selector reads one top-level string field of a JSON object.
- Old versions can't be resolved by number; only the latest version is used.
- Runners older than v0.3.20 do not mask resolved values in their logs.

## Next

- [Manage organisation secrets](../guides/organisation-secrets.md)
- [Move destination credentials into secrets](../guides/move-destination-secrets.md)
- [Organisation secrets reference](../reference/organisation-secrets.md)

Decision records: [Org secret store](https://github.com/understory-io/forest/blob/main/docs/decisions/org-secret-store.md), [Destinations refer to org secrets by URI](https://github.com/understory-io/forest/blob/main/docs/decisions/terraform-secret-references.md).
