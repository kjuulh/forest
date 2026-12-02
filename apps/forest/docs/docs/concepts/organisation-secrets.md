# Organisation Secrets

After v0.3.19, each organisation can keep **secrets** in Forest: API tokens and keys that Forest features use on the organisation's behalf. The first such feature is an event sink's credential. They work like GitHub Actions secrets:

- **Write-only.** An organisation admin adds a value once and can replace or delete it. Nobody can read it back, admins included. Members see names, versions and who last changed each secret.
- **Used, not handed out.** Only Forest itself reads a value, at the moment a feature needs it, for example when sending a delivery. Each read is recorded with its purpose.
- **Organisation-scoped.** A secret belongs to one organisation and is only used for that organisation's integrations.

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

## Limits today

- Any integration in the organisation may use any of its secrets. Per-project or per-destination restrictions are not built yet.
- Values are managed in the Forest UI. There is no CLI command yet.
- Destination credentials do not use secrets yet.

## Next

- [Manage organisation secrets](../guides/organisation-secrets.md)
- [Organisation secrets reference](../reference/organisation-secrets.md)
