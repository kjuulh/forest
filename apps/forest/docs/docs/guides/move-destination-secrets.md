# Move Destination Credentials into Secrets

Since v0.3.20: how to replace a credential a destination holds as sensitive metadata (an AWS secret key, a provider token, `forest_token`) with a reference to an organisation secret, without the value passing through your terminal.

You need to be an **organisation admin**. Background: [Organisation Secrets](../concepts/organisation-secrets.md).

If you want to replace a shared Terraform credential with a read-only plan
identity and a write identity for deploy, use
[Terraform phase credentials](../reference/organisation-secrets.md#terraform-phase-credentials)
instead of moving the same value.

## 1. Find the credentials

```bash
forest destination list -o acme
```

Hidden values show as `••••••••`. In Forage, the destination's page marks each one **move to a secret**.

## 2. Move each value

```bash
forest destination metadata move-to-secret -o acme --name prod-infra --key forest_token --secret forest-runs-token
```

Forest reads the stored value, saves it as the secret `forest-runs-token`, and replaces the metadata value with `secret://acme/forest-runs-token`. It prints the reference:

```text
secret://acme/forest-runs-token
```

The next release resolves it: Terraform still sees `TF_VAR_forest_token`, and the release log shows `forest: forest_token = secret://acme/forest-runs-token (version 1)`.

Moving into a secret name that already exists is refused (`secret '<name>' already exists`), so an existing secret such as a live integration token is never replaced by accident. Pass `--overwrite` only when you mean to replace it. If several destinations share one credential, move it once, then point the others at the reference:

```bash
forest destination update -o acme --name dev-infra --metadata forest_token=secret://acme/forest-runs-token
```

## 3. Rotate the credential

The old value is still in the destination's change history, which Forest keeps. Treat it as exposed to anyone who can read that history:

1. Issue a new credential at its provider (a new app token, a new AWS access key).
2. Store it: `printf '%s' "$NEW_TOKEN" | forest secret set forest-runs-token -o acme`.
3. Run a release, or wait for the next one, and check it succeeds.
4. Revoke the old credential at the provider.

## 4. If Terraform manages the destination

Change the configuration before the next `terraform apply`, or the apply sends the old raw value back:

```hcl
resource "forest_destination" "prod_infra" {
  # ...
  metadata = {
    forest_token = "secret://acme/${forest_organisation_secret.forest_runs_token.name}"
  }
  # remove forest_token from sensitive_metadata
}
```

See [Manage Forest with Terraform](manage-forest-with-terraform.md#secret-references-in-destinations).

## If a release fails

| Error | Fix |
|---|---|
| `refers to secret://acme/<name>, which does not exist` | `forest secret set <name> -o acme`, or fix the reference |
| `belongs to another organisation` | A destination may only use its own organisation's secrets |
| `this Forest server has no secret store configured` | The operator must configure a key provider ([Operate Organisation Secrets](operate-organisation-secrets.md)) |

Reference: [Organisation Secrets reference](../reference/organisation-secrets.md).
