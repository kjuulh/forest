# Manage Organisation Secrets

Since v0.3.20: how to store, replace and delete the credentials your organisation's integrations use, such as a Dash0 ingest token. Like GitHub Actions secrets, values are **write-only**: once saved, nobody can read a value back, organisation admins included. Integrations refer to a secret by its name.

Background: [Organisation Secrets](../concepts/organisation-secrets.md). Server setup and the API: [Organisation Secrets reference](../reference/organisation-secrets.md).

## Who can do what

| You are | You can |
|---|---|
| Organisation member | See the list: each secret's name, version, and when and by whom it was last updated; since v0.3.21 also its description, rotation, who may use it, what uses it, and its versions |
| Organisation admin | Add, replace and delete secrets, and pick one as an integration's credential; since v0.3.21 also change settings and disable versions |

## Add a secret

1. Open **Organisation settings → Secrets**.
2. Under **New secret**, fill in:
   - **Name**: 1-128 characters of letters, digits, `-`, `_` and `.`, for example `dash0-ingest`.
   - **Value**: the credential, up to 64 KiB. The field is a password field and is never filled in again.
3. Choose **Add secret**. The page confirms **Secret dash0-ingest saved.**

Saving a name that already exists replaces its value, the same as **Replace value** below.

## Replace a value

Rotate a token by replacing the value; integrations keep using the same name.

1. On **Secrets**, find the secret.
2. Type the new value into its **New value** field and choose **Replace value**.

Its **Version** goes up by one. The next delivery that uses it sends the new value.

## Delete a secret

Choose **Delete** next to the secret and confirm.

Destinations that refer to it fail their next release with an error naming the secret. Integrations that name the secret stop delivering: each delivery fails with "the secret '<name>' does not exist in this organisation" until you add it again or pick another **Credential**. Failed deliveries can be resent from the integration's page.

## Restrict who may use a secret

Since v0.3.21. By default any destination or integration in the organisation may use any of its secrets. To narrow that:

1. On **Secrets**, choose the secret's name.
2. Check **Used by**, so you don't cut off a destination or integration that needs it.
3. Under **Settings → Allowed uses**, write one selector per line, for example:

   ```text
   destination:prod-*
   integration:0193a1b2-0000-7000-8000-00000000abcd
   ```

   `destination:`, `environment:`, `project:` and `integration:` are the kinds; `*` matches any characters except `/`, and `**` matches any characters (for destination names such as `flux-dev/home/001`).
4. Choose **Save settings**.

Any other use now fails closed: a release stops before its destination runs, with an error naming the secret and the policy, and the refusal shows in the audit log. Clear the field to allow any use again.

While a secret has a policy, only an organisation admin can make a destination refer to it. Members would otherwise be able to name a new destination to match the policy.

From the CLI: `forest secret policy prod-deployer --allow 'destination:prod-*' -o acme`, and `--allow-any` to clear.

## Flag a secret for rotation

Since v0.3.21. Set **Rotate after (days)** on the secret's page (or `forest secret update <name> --rotate-after-days 90`). Once its value is older than that, the list shows **Rotation due** until you replace the value.

## Revoke a leaked value

Since v0.3.21. If a value leaks, revoke it at the provider first, then:

1. On the secret's page, under **Versions**, choose **Disable** next to the leaked version and confirm (CLI: `forest secret disable-version <name> <version>`).
2. If that was the latest version, every use of the secret now fails with an error saying so; Forest never falls back to an older value. Set a new value to recover.

Disabling cannot be undone.

## From the command line

```bash
printf '%s' "$DASH0_TOKEN" | forest secret set dash0-ingest -o acme
forest secret set gcp-key -o acme --from-file key.json
forest secret list -o acme
forest secret delete dash0-ingest -o acme

# since v0.3.21
forest secret show dash0-ingest -o acme
forest secret update dash0-ingest --description "Dash0 ingest token" --rotate-after-days 90 -o acme
forest secret versions dash0-ingest -o acme
```

`set` never takes the value as an argument. See the [CLI reference](../reference/organisation-secrets.md#cli).

## Use a secret in a destination

Set a metadata value to `secret://<organisation>/<name>`, on the destination's page (start typing `secret://` to pick one) or with the CLI:

```bash
forest destination update -o acme --name prod-infra --metadata forest_token=secret://acme/forest-runs-token
```

Since v0.3.21, store several related values as one JSON secret and pick a field with `#<key>`:

```bash
printf '%s' '{"access_key":"…","secret_key":"…"}' | forest secret set prod-deployer -o acme
forest destination update -o acme --name prod-infra \
  --metadata aws_access_key_id=secret://acme/prod-deployer#access_key \
  --metadata aws_secret_access_key=secret://acme/prod-deployer#secret_key
```

To move a credential a destination already holds, see [Move destination credentials into secrets](move-destination-secrets.md). Since v0.3.21, `forest destination create` and `update` warn when you store a raw value under a key named like a credential.

## Use a secret in an integration

On an event sink's install or edit form, choose the secret in **Credential**. The list shows only your organisation's secrets, by name. See [Send Deployment Events to Dash0](integration-event-sinks.md).

## Good practice

- Store the narrowest credential that works, for example a Dash0 token that can only ingest logs into one dataset.
- Never paste a value into a mapping script, `forest.cue`, a destination's metadata, a ticket or a chat. Store it here and refer to it by name (`secret://<organisation>/<name>` in destination metadata).
- When someone with access to a token leaves, replace the value at the source (revoke the token in Dash0), then **Replace value** here.
