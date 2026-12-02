# Manage Organisation Secrets

After v0.3.19: how to store, replace and delete the credentials your organisation's integrations use, such as a Dash0 ingest token. Like GitHub Actions secrets, values are **write-only**: once saved, nobody can read a value back, organisation admins included. Integrations refer to a secret by its name.

Background: [Organisation Secrets](../concepts/organisation-secrets.md). Server setup and the API: [Organisation Secrets reference](../reference/organisation-secrets.md).

## Who can do what

| You are | You can |
|---|---|
| Organisation member | See the list: each secret's name, version, and when and by whom it was last updated |
| Organisation admin | Add, replace and delete secrets, and pick one as an integration's credential |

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

## From the command line

```bash
printf '%s' "$DASH0_TOKEN" | forest secret set dash0-ingest -o acme
forest secret set gcp-key -o acme --from-file key.json
forest secret list -o acme
forest secret delete dash0-ingest -o acme
```

`set` never takes the value as an argument. See the [CLI reference](../reference/organisation-secrets.md#cli).

## Use a secret in a destination

Set a metadata value to `secret://<organisation>/<name>`, on the destination's page (start typing `secret://` to pick one) or with the CLI:

```bash
forest destination update -o acme --name prod-infra --metadata forest_token=secret://acme/forest-runs-token
```

To move a credential a destination already holds, see [Move destination credentials into secrets](move-destination-secrets.md).

## Use a secret in an integration

On an event sink's install or edit form, choose the secret in **Credential**. The list shows only your organisation's secrets, by name. See [Send Deployment Events to Dash0](integration-event-sinks.md).

## Good practice

- Store the narrowest credential that works, for example a Dash0 token that can only ingest logs into one dataset.
- Never paste a value into a mapping script, `forest.cue`, a destination's metadata, a ticket or a chat. Store it here and refer to it by name (`secret://<organisation>/<name>` in destination metadata).
- When someone with access to a token leaves, replace the value at the source (revoke the token in Dash0), then **Replace value** here.
