# Integration events and event sinks

forest-server since v0.3.20 (detect: the `classified as` log line); in Forage, a **Secrets** entry in Organisation settings. The Event sink card appears only when the operator offers a sink to the organisation.

## What exists

- **GitHub PR previews (after v0.3.24, private HubSpot pilot).** The check finishes with the preview. Expand **OpenTofu plan** for redacted changes or **Debug** for routing and revision. **View in Forest** and the check details open the exact run. See its Logs for the unshortened resource display. Replacements count as both add and destroy. A preview cannot be approved or applied. The deployment event sink does not receive these changes.

- **Integration event.** A Terraform deploy whose plan creates or updates a workload resource beyond tags writes one `forest.integration_event.v1` event: `deployment.succeeded` or `deployment.failed`. Workload resources are an ECS service or task definition, a Lambda function, a Kubernetes workload, or a Helm release. Plan stages, no-op, tag-only and infrastructure-only applies write none.
- **Event sink.** Org-scoped. It combines an operator-defined sink kind (for example `dash0`, an OTLP logs endpoint), a credential (an org secret's name), filters (projects, environments, `deployment.*`) and a **Rhai mapping** from the event to the sink's payload. Up to v0.3.21 it lives in Forage only. After v0.3.21 forest-server stores it (`EventSinkService`; detect: the provider documents `forest_event_sink`, and the sink's Forage page says "Can also be managed with Terraform"). Forage still delivers, previews and lists deliveries. Its name is its identity and cannot be renamed.
- **Delivery.** At least once, retried for 24 h, visible per delivery on the integration's page. It never affects a deploy.
- **GitHub PR rollout (Forage after v0.3.24, private HubSpot pilot only).** The enrolled PR's check and sticky comment follow the exact recorded merge commit. Waiting for the merge release means no unique matching pipeline yet. Read **Release plan** for the saved counts and expand **OpenTofu plan** for changed attributes. **Last PR preview** is only for comparison. **Review in Forest** opens the approval stage; the App neither releases nor approves. This works even for infrastructure-only changes without an integration event.
  New single-root HubSpot releases after v0.3.24 retain their own redacted counts and excerpt. Look for `forest_pr_plan_state` starting with `release:` on the release annotation. Never use a preview to infer the saved plan.
  The comment's small stage image uses a different signed URL for each state. GitHub may cache it. Anyone with the URL can see the destination, stage states and plan counts. The image contains no IDs or attributes; use the text plan if images are blocked.

## Doing things

- **Deployment markers in Dash0 for a service.** An org admin stores an ingest-only Dash0 token on **Organisation settings → Secrets**, then adds an Event sink integration with sink `dash0`, that secret as its **Credential**, the project and environment filters, and the default template. Do **not** add a Terraform action, a CI step or a component input to a service for this (managing the sink itself with `forest_event_sink` is fine). Guide: `apps/forest/docs/docs/guides/integration-event-sinks.md`.
- **Managing a sink as code (after v0.3.21).** Use the in-repo Terraform provider's `forest_event_sink` (`name`, `sink`, `credential` = secret name, `projects`/`environments`/`event_types`, `mapping = file(...)`, `enabled`). Import an existing one with `terraform import forest_event_sink.<x> <org>/<name>`. Forest compiles the mapping and checks that the credential exists on apply. A `sink` kind the org is not offered is not caught at plan time: check the sink's page. Writes need an org admin or an org app token.
- **Environment names differ from what services report.** The default Dash0 template (after v0.3.21) starts with a `switch event.environment { ... _ => event.environment }` table. Add a line such as `"prod" => "production",`. The original stays in the attribute `forest.environment`.
- **Writing or debugging a mapping.** The script gets `event` and returns a map, an array of maps, or `()` to skip. Use **Preview** on the integration's page, which sends nothing, and **Send test** for one real send. Schema and limits: `apps/forest/docs/docs/reference/integration-events.md`.
- **"No marker appeared".** Check, in order:
  1. Did the release log say `classified as rollout`?
  2. Do the integration's filters match the project and environment?
  3. What does the delivery's status and last error say?
  4. Does the mapping's `service.name` match the service's own telemetry?
  A no-op redeploy correctly produces no marker.
- **Credentials.** They are organisation secrets: write-only, encrypted by Forest, managed by org admins on the Secrets page, and picked by name as an integration's Credential. Nobody can read a value back. Never put a token in a mapping, `forest.cue` or a destination's metadata (since v0.3.20 a destination refers to a secret as `secret://<org>/<name>`; see `secrets.md`), and never print one. Guide: `apps/forest/docs/docs/guides/organisation-secrets.md`.
- **New sinks or organisations.** This is Forage operator configuration (`FORAGE_EVENT_SINKS` in infrastructure-platform), naming endpoint, headers and auth scheme but no credential. It is not a CLI command. Confirm with the user before changing it.

There is no CLI for integrations yet. The interfaces are the Forage UI and, for event sinks after v0.3.21, the Terraform provider or the `EventSinkService` gRPC API.
