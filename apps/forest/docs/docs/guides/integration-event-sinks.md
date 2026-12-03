# Send Deployment Events to Dash0

How to put a marker on Dash0 dashboards each time Forest rolls one of your services out. It needs Forest v0.3.20 or later, and a Dash0 sink that the Forest operator has offered to your organisation. If the integrations page has no **Event sink** card, ask the operator ([For operators](#for-operators)).

Background: [Integration Events](../concepts/integration-events.md).

## Store the Dash0 token as an organisation secret

You need to be an organisation **admin** for every step in this guide.

1. In Dash0, create an auth token that can only **ingest logs** into the `default` dataset.
2. In Forest, open **Organisation settings → Secrets** and add it under **New secret**: **Name** `dash0-ingest`, **Value** the token. Then choose **Add secret**.

Forest encrypts the value, and nobody can read it back. [Manage organisation secrets](organisation-secrets.md) covers replacing and deleting it.

## Add the integration

1. In Forest, open **Organisation settings → Integrations** and choose **Event sink**.
2. Fill in the form:
   - **Name**, for example `dash0`: up to 64 letters, digits, `-`, `_` and `.`. After v0.3.21 the name identifies the sink and cannot be changed later.
   - **Sink**: `dash0`.
   - **Credential**: `dash0-ingest`, the secret from the previous step. A sink that sends a credential requires one.
   - **Projects** and **Environments**: comma-separated, empty for all. For example `understory-agent` and `dev`.
   - **Event types**: `deployment.*` (both succeeded and failed).
   - **Mapping (Rhai)**: prefilled with the Dash0 template. Keep it unless your service's telemetry uses a different `service.name` than the Forest project name (see below).
3. Choose **Install event sink**. A syntax error in the mapping, a missing credential or a secret that doesn't exist is shown on the form, and nothing is saved.

## Or manage the sink with Terraform

After v0.3.21, Forest stores event sinks, so the in-repo provider manages them as `forest_event_sink` (detect: the provider's docs list `forest_event_sink`, and the sink's Forage page says it can be managed with Terraform). Instead of the form above:

```hcl
resource "forest_event_sink" "dash0" {
  name         = "dash0"
  sink         = "dash0"
  credential   = "dash0-ingest"     # the secret's name, never its value
  environments = []                 # empty = all
  event_types  = ["deployment.*"]
  mapping      = file("${path.module}/dash0.rhai")
}
```

Copy the default mapping from the install form (or [`dash0_template.rhai`](https://github.com/understory-io/forest/blob/main/apps/forage/crates/forage-core/src/integrations/event_sink/dash0_template.rhai)) into `dash0.rhai`. Forest compiles the mapping and checks that the credential is one of the organisation's secrets on every apply. Preview, Send test and Deliveries stay on the sink's page in Forest. To adopt a sink created in the UI, run `terraform import forest_event_sink.dash0 <organisation>/<name>`.

## Check the mapping before anything is sent

On the integration's page, pick an event in the **Event** list. These are the organisation's latest 20; with none yet, Forest uses a sample. Then choose **Preview**. The page shows the exact payload the sink would receive, or the script error, plus any `print` output. Preview sends nothing.

To check the whole path to Dash0, choose **Send test**. Forest delivers the previewed payload once, with `forest.test=true` added to its attributes, and the result appears under **Deliveries**.

## Match your service's name in Dash0

Dash0 joins a deployment marker to your telemetry by `service.name`, plus `service.namespace` when your service sets one. The template uses the Forest project name:

```rhai
resource: #{
    "service.name": event.project,
    ...
}
```

If your service reports a different name, change that line, for example `"service.name": "agent"`, then **Preview** and **Save**.

Dash0 also matches markers by `deployment.environment.name`. When your services report another environment name than Forest's, edit the table at the top of the template (after v0.3.21, new sinks get it; older sinks can paste it in):

```rhai
let environment = switch event.environment {
    "prod" => "production",
    _ => event.environment,
};
```

Forest's own name stays available as the attribute `forest.environment`.

## See the marker

1. Deploy a change that rolls the service out, such as a new image.
2. The deploy log shows `forest: this apply is classified as rollout (…)`.
3. On the integration's page, the new delivery turns `delivered` within a few seconds.
4. In Dash0, open a dashboard for the service with **Deployments** annotations enabled, using the `default` dataset and a time range covering the deploy.

A release that changes nothing logs `classified as none` and produces no marker.

## When a delivery fails

| Status | Meaning | What to do |
|---|---|---|
| `retrying` | Temporary failure (timeout, 429, 5xx), or Forest's secret store is briefly unavailable. Forest retries with backoff for up to 24 h. | Usually nothing. Check **Last error** if it persists. |
| `failed` | The sink rejected the request (other 4xx), the mapping threw, the integration has no **Credential** but its sink needs one, the credential secret doesn't exist, Forest refused to resolve it (for example its secret store is off), or 24 h of retries ran out. | Fix the cause, then **Resend**. A 401/403 means the token is wrong or lacks ingest access: replace the secret's value on the Secrets page. A refused secret is for the Forest operator. |
| `skipped` | The mapping returned `()` for this event. | Expected if your script filters events. **Resend** works here too, after changing the mapping. |

## For operators

A sink is Forage operator configuration: the endpoint, fixed headers, and how a credential is sent. Define it in `FORAGE_EVENT_SINKS` ([reference](../reference/integration-events.md#operator-configuration)); Understory sets it in infrastructure-platform.

Operators hold no credentials for sinks. Each organisation stores its own token as an organisation secret and picks it as the integration's **Credential**. Forest needs its secret store configured ([Organisation secrets reference](../reference/organisation-secrets.md)). Rotating a token is replacing the secret's value, which the next delivery uses.
