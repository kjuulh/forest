# Integration events and event sinks

forest-server since v0.3.20 (detect: the `classified as` log line); in Forage, a **Secrets** entry in Organisation settings. The Event sink card appears only when the operator offers a sink to the organisation.

## What exists

- **Integration event.** A Terraform deploy whose plan creates or updates a workload resource beyond tags writes one `forest.integration_event.v1` event: `deployment.succeeded` or `deployment.failed`. Workload resources are an ECS service or task definition, a Lambda function, a Kubernetes workload, or a Helm release. Plan stages, no-op, tag-only and infrastructure-only applies write none.
- **Event sink.** Org-scoped. It combines an operator-defined sink kind (for example `dash0`, an OTLP logs endpoint), a credential (an org secret's name), filters (projects, environments, `deployment.*`) and a **Rhai mapping** from the event to the sink's payload. Up to v0.3.21 it lives in Forage only. After v0.3.21 forest-server stores it (`EventSinkService`; detect: the provider documents `forest_event_sink`, and the sink's Forage page says "Can also be managed with Terraform"). Forage still delivers, previews and lists deliveries. Its name is its identity and cannot be renamed.
- **Delivery.** At least once, retried for 24 h, visible per delivery on the integration's page. It never affects a deploy.
- **GitHub PR status.** With a connected GitHub installation, any release whose recorded commit GitHub merged as one pull request gets a check and sticky comment on it. The annotation needs `--commit-sha` and a GitHub `--repo-url` in the installation's account. Destinations with `forest_github_source` show a proposed OpenTofu plan before merge and the actual pipeline stages, approval state and saved plan after merge. Plans show masked native text with a summary and a full-log link for long output. A failed plan's diagnostics stay in Forest. A forget removes the resource from state without destroying it.
- **GitHub checks and deployments on the commit (Forage after v0.3.25).** A release also shows on its recorded commit: check runs `Forest / <destination> plan` and `Forest / <destination> deploy` (queued, in progress, `action_required` while a plan waits for approval, then the outcome; the summary is the plan's change line; Details opens the release) and one GitHub deployment per environment. Releases a trigger creates on a push or merge show from the moment they exist. Servers up to v0.3.25 published one `Forest / <environment>` check instead, first when a stage finished. No pull request is needed. Deployments appear only if the GitHub App has the Deployments permission.
  The comment's stage image uses a different signed URL for each state. GitHub may cache it. Anyone with the URL can see the destination and stage states. The image contains no plan details.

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
