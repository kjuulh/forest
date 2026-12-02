# Integration events and event sinks

forest-server since v0.3.20 (detect: the `classified as` log line); in Forage, a **Secrets** entry in Organisation settings. The Event sink card appears only when the operator offers a sink to the organisation.

## What exists

- **Integration event.** A Terraform deploy whose plan creates or updates a workload resource beyond tags writes one `forest.integration_event.v1` event: `deployment.succeeded` or `deployment.failed`. Workload resources are an ECS service or task definition, a Lambda function, a Kubernetes workload, or a Helm release. Plan stages, no-op, tag-only and infrastructure-only applies write none.
- **Event sink integration.** Org-scoped, in Forage. It combines an operator-defined sink (for example `dash0`, an OTLP logs endpoint), filters (projects, environments, `deployment.*`) and a **Rhai mapping** from the event to the sink's payload.
- **Delivery.** At least once, retried for 24 h, visible per delivery on the integration's page. It never affects a deploy.

## Doing things

- **Deployment markers in Dash0 for a service.** An org admin stores an ingest-only Dash0 token on **Organisation settings → Secrets**, then adds an Event sink integration with sink `dash0`, that secret as its **Credential**, the project and environment filters, and the default template. Do **not** add a Terraform action, a CI step or a component input for this. Guide: `apps/forest/docs/docs/guides/integration-event-sinks.md`.
- **Writing or debugging a mapping.** The script gets `event` and returns a map, an array of maps, or `()` to skip. Use **Preview** on the integration's page, which sends nothing, and **Send test** for one real send. Schema and limits: `apps/forest/docs/docs/reference/integration-events.md`.
- **"No marker appeared".** Check, in order:
  1. Did the release log say `classified as rollout`?
  2. Do the integration's filters match the project and environment?
  3. What does the delivery's status and last error say?
  4. Does the mapping's `service.name` match the service's own telemetry?
  A no-op redeploy correctly produces no marker.
- **Credentials.** They are organisation secrets: write-only, encrypted by Forest, managed by org admins on the Secrets page, and picked by name as an integration's Credential. Nobody can read a value back. Never put a token in a mapping, `forest.cue` or a destination's metadata (since v0.3.20 a destination refers to a secret as `secret://<org>/<name>`; see `secrets.md`), and never print one. Guide: `apps/forest/docs/docs/guides/organisation-secrets.md`.
- **New sinks or organisations.** This is Forage operator configuration (`FORAGE_EVENT_SINKS` in infrastructure-platform), naming endpoint, headers and auth scheme but no credential. It is not a CLI command. Confirm with the user before changing it.

There is no CLI for integrations yet; the Forage UI is the interface.
