# Integration Events Reference

Forest since v0.3.20. Background: [Integration Events](../concepts/integration-events.md).

## GitHub PR rollout status

After v0.3.25, for a destination with `forest_github_source`, the App's original comment and head check switch from the proposed plan to the merged release. This uses Forest release, approval and pipeline events, not an event sink. An infrastructure-only change can therefore appear on the PR without producing a deployment marker. The pinned HubSpot pilot that first did this, with `FORAGE_GITHUB_PR_PREVIEW`, is removed.

The App matches the GitHub merge commit to the commit recorded on the release. This is not a build attestation. Missing or ambiguous matches have no release link in the comment. The latest completed preview check shows interim merge progress as neutral. A final deployment result cannot be replaced by a later attempt. The release link opens Forest for review; the App cannot approve the plan. **Deployed** requires a successful deploy stage and matching destination step, not just a successful plan. The status does not establish a state version or apply counts.

After v0.3.24, new single-root HubSpot releases retain a separate, redacted plan summary and resource excerpt on the release annotation. It describes the saved plan for that plan step, not the PR preview or the result of applying it. Older releases do not have this excerpt. After v0.3.25, new single-root releases of any destination with `forest_github_source` retain the plan counts the same way. A resource excerpt is kept only when the destination sets [`forest_pr_plan_excerpt`](configuration-files.md#plan-excerpt-on-pull-requests).

**Release plan** shows the planned counts through approval and deployment. Expand **OpenTofu plan** for changed attributes. With no resource changes there is no diff to expand. **Review in Forest** opens the approval stage. **Last PR preview** keeps the last successful preview of this head separate, including while the release is still being planned. A missing release plan is never filled from the preview. Commit and intent IDs are in **Debug**.

The image above the comment shows the preview alone before merge, then **Plan → Approval → Deploy**. `+`, `~` and `−` are planned additions, changes and destroys, not apply results. Each state has a new signed image URL. Anyone with that URL can see the destination, stage indicators and counts, but not the diff or release identifiers. If images are blocked, the status and plan remain in the text.

## GitHub PR status for every project

After v0.3.25, Forage publishes a release on its pull request for every project of an organisation with a connected GitHub installation. No repository or pull request is configured. Forest's release, approval and pipeline events select what to publish, and a pull request with no Forest release gets no check and no comment.

| Release | Published on | Shows |
|---|---|---|
| Any release with a recorded commit and `--repo-url` on GitHub, including `forest release annotate` from CI | The one pull request GitHub merged as exactly that commit | One row per pipeline stage (or per destination when there is no pipeline) with its state, and a link to the release |
| Protected-branch release of a destination with `forest_github_source` | The same pull request | Plan → Approval → Deploy with plan counts and the pipeline image |
| Proposed release of such a destination | The pull request Forest admitted it for, while that head is open and it is the newest proposal | Plan counts and the pipeline image |

The repository must belong to the account of the organisation's GitHub installation and be visible to it. The comment never contains resource attributes, addresses, logs or diagnostics: a failed stage says only that it failed. A commit GitHub attributes to several pull requests and a direct push stay unlinked. Each project has its own check and comment on the pull request, so several projects released from one repository do not overwrite each other. The check stays open while any stage is running or waiting, then completes with the release's final outcome; a later re-release of the same artifact does not reopen it. Releases created before the Forage rollout are not published afterwards, and re-running the check does not start anything.

## GitHub PR previews

With [`forest_pr_plan_excerpt`](configuration-files.md#plan-excerpt-on-pull-requests) set on the destination, **Logs** on the preview run shows the changed resources as OpenTofu rendered them, without the output section or provider diagnostics, and the comment shows them under **OpenTofu plan**. OpenTofu hides attributes marked sensitive. Avoid putting secrets in unmarked fields. Without the setting a pull request shows counts only. The preview cannot be applied and does not produce a deployment event.

The App edits one PR comment and mirrors it in the head check. The check finishes when the preview succeeds or fails. Unavailable and stale previews are neutral. Re-running the check reports the current preview on a new check, without applying it. **View in Forest** and the check details open the exact run.

Each destination shows counts for add, change, destroy, replace and import. A replacement counts as both an add and a destroy. Expand **OpenTofu plan** for resource changes or **Debug** for routing and revision details. The comment is limited to 32 KiB, with up to 4 KiB per resource and 12 KiB per destination before escaping. A truncated display links to the run logs. Counts cover the whole plan.

## Event schema

`schema: forest.integration_event.v1`. Fields are only added within v1. A rename or removal ships as v2, alongside v1.

| Field | Type | Notes |
|---|---|---|
| `schema` | string | `forest.integration_event.v1` |
| `id` | string (UUIDv7) | Stable across redelivery; use it to deduplicate |
| `type` | string | `deployment.succeeded` or `deployment.failed` |
| `occurred_at` | RFC 3339 | When the release finished, not when it was sent |
| `organisation`, `project`, `environment` | string | |
| `destination.name`, `destination.type` | string | For example `dev/eu-west-1/ecs`, `forest/terraform@1` |
| `release.id`, `release.intent_id`, `release.artifact_id` | string | |
| `release.slug` | string or null | |
| `release.started_at`, `release.completed_at` | RFC 3339 | |
| `version` | string | The annotation's version, else its commit SHA |
| `revision.commit_sha` | string | May be empty |
| `revision.branch`, `revision.repo_url`, `revision.commit_message` | string or null | |
| `actor.username`, `actor.source_type`, `actor.run_url` | string or null | |
| `error` | string or null | The failure for `deployment.failed` |
| `changes.kind` | string | Always `rollout` for deployment events |
| `changes.resources[]` | object | `address`, `type`, `actions`, `attributes`. Attribute names only, never values |

A rollout is a create or update, beyond `tags`/`tags_all`, of one of:
- `aws_ecs_service`, `aws_ecs_task_definition`;
- `aws_lambda_function`;
- `kubernetes_deployment`(`_v1`), `kubernetes_stateful_set`(`_v1`), `kubernetes_daemonset`, `kubernetes_daemon_set_v1`;
- `helm_release`.

Durable event subscribers receive each event as an org event: `resource_type = integration_event`, `action = <type>`, `metadata.payload` = the event JSON. `EventService/ListIntegrationEvents` returns the newest events for an organisation, optionally for one `project`: Member access, `limit` defaults to 20, maximum 100.

## Mapping contract (Rhai)

The script sees `event`, the document above, as a read-only map. A missing key reads as `()`. It returns one of:

| Return | Effect |
|---|---|
| a map, or an array of maps | The payload; for `otlp_logs`, one log record each |
| `()` | Skip this event; the delivery is `skipped` |
| a thrown error | The delivery is `failed` with the error |

Limits:
- 16 KiB of source;
- 100,000 operations and a 50 ms wall clock;
- strings up to 64 KiB, arrays and maps up to 1,000 items;
- no `import` or modules;
- `print`/`debug` show only in Preview.

The default Dash0 template is [`dash0_template.rhai`](https://github.com/understory-io/forest/blob/main/apps/forage/crates/forage-core/src/integrations/event_sink/dash0_template.rhai). After v0.3.21 it starts with an environment-name table (`switch event.environment { _ => event.environment }`, identity by default) whose result becomes `deployment.environment.name`, and adds the attribute `forest.environment` with Forest's own name.

### `otlp_logs` record

| Key | Becomes |
|---|---|
| `event_name` | OTLP `eventName` and attribute `event.name` |
| `time` | `timeUnixNano` (RFC 3339 input) |
| `severity` | `severityText` and `severityNumber`: `TRACE`, `DEBUG`, `INFO`, `WARN`, `ERROR`, `FATAL` |
| `body` | String body |
| `resource` | Resource attributes; records with identical resources share one `resourceLogs` entry |
| `attributes` | Log record attributes |

Values may be strings, integers, floats or booleans. `()` values are dropped.

## Filters

| Field | Matches |
|---|---|
| Projects | Comma-separated project names; empty = all |
| Environments | Comma-separated environments; empty = all |
| Event types | Comma-separated types; `deployment.*` matches by prefix; empty = all |

## Delivery

| Status | When |
|---|---|
| `pending` | Recorded, not yet attempted, or resent |
| `retrying` | 408, 429, 5xx, a network error, or Forest's secret store or integration store temporarily unavailable. Backoff starts at 30 s, doubles to at most 30 min with jitter, and honours `Retry-After`; retries stop 24 h after the first attempt |
| `delivered` | Any 2xx |
| `failed` | Another 4xx, a mapping error, a missing or refused credential (below), a sink that was deleted, 100 attempts without a recorded outcome, or retries exhausted |
| `skipped` | The mapping returned `()` |

**Resend** puts a `failed` or `skipped` delivery back to `pending` with a fresh 24 h retry window.

- Each request times out after 10 s. `last_error` holds at most 500 characters and never a response body or credential.
- Delivery is at least once. A worker leases a delivery while it sends, and its outcome is recorded only while it still holds the lease, so a slow worker cannot overwrite a newer attempt.
- Every resource in an `otlp_logs` request carries `forest.organisation` = the integration's organisation, overwriting whatever the mapping set.
- Each delivery is recorded as an event stream (`forage-event-delivery`). The deliveries table shown on the integration's page is built from it, and terminal deliveries leave that table after `FORAGE_EVENT_DELIVERY_RETENTION_DAYS` (default 30). The streams themselves are kept.

## Event sink definitions

After v0.3.21 forest-server stores each organisation's event sinks; detect it by `EventSinkService` in `apps/forest/interface/proto/forest/v1/event_sinks.proto`. Forage's pages and the `forest_event_sink` Terraform resource both use it.

| Field | Rule |
|---|---|
| `name` | 1-64 characters of `A-Z a-z 0-9 - _ .`; identifies the sink in its organisation and cannot change |
| `sink` | A sink kind from the operator's list (below). Forest checks only the same grammar as `name`; Forage reports a kind the organisation is not offered |
| `credential` | Optional name of an organisation secret; Forest refuses a name that is not one |
| `projects`, `environments`, `event_types` | Lists; empty matches all. Entries are trimmed, de-duplicated, at most 128 characters without commas, at most 100 per list. `*` is allowed only as a trailing `.*` on event types |
| `mapping` | Rhai, compiled by Forest on every write with the limits above |
| `enabled` | A paused sink receives nothing |

| RPC | Who |
|---|---|
| `CreateEventSink`, `UpdateEventSink`, `DeleteEventSink` | Organisation admins (and organisation app tokens) |
| `GetEventSink` (by name or id), `ListEventSinks` | Organisation members; `ListEventSinks` with no organisation is service-account only |
| `ImportEventSink` | Service account only; creates a sink with a given id |

- Creating a sink that exists with the same definition returns it; another definition is `ALREADY_EXISTS`.
- `UpdateEventSink` changes only the fields it sends. With `expected_revision`, a sink changed since is `ABORTED`.
- A deleted sink's deliveries fail with "the event sink no longer exists". Creating it again gives a new id and a new delivery history.
- On upgrade, Forage copies the event sinks it stored before into Forest once, keeping their ids, before it reads any more events.

## Operator configuration

Forage environment variables. Without `FORAGE_EVENT_SINKS`, event sinks are off and nothing is ingested or sent. Delivery also needs `FOREST_SERVICE_ACCOUNT_API_KEY`, the service account that resolves credentials.

Integration configs (Slack tokens and webhook signing secrets included) are sealed with AES-256-GCM, bound to the integration and organisation. Since v0.3.21 Forage needs one of these with a database, or refuses to start:

| Variable | Use |
|---|---|
| `FORAGE_INTEGRATIONS_KMS_KEY_ID` | AWS KMS key ARN. Each config gets a fresh data key wrapped with `kms:Encrypt`, encryption context `forage:organisation` and `forage:integration`. Deployed Forage uses this |
| `INTEGRATION_CONFIG_KEY` | Without KMS: at least 32 random bytes, base64 or raw (`openssl rand -base64 48`). Must differ from `INTEGRATION_ENCRYPTION_KEY`. With KMS also set, it only reads rows it sealed earlier |
| `INTEGRATION_ENCRYPTION_KEY` | Legacy, read-only: opens configs written by the retired XOR encoding so they can be re-sealed. Unset it once the startup log reports `legacy_remaining = 0`, then rotate the Slack tokens and webhook secrets it protected |
| `FORAGE_INSECURE_DEV_INTEGRATION_KEY=true` | Local development only: a public key stands in when neither key is set |

On start, Forage re-seals every config not in the current format and logs `resealed`, `failed` and `legacy_remaining`, never a config.

`FORAGE_EVENT_SINKS` is a JSON list:

```json
[{
  "name": "dash0",
  "kind": "otlp_logs",
  "endpoint": "https://ingress.eu-west-1.aws.dash0.com/v1/logs",
  "headers": {"Dash0-Dataset": "default"},
  "auth": {"scheme": "bearer"},
  "organisations": ["understory"]
}]
```

- The endpoint must use `https://`; `http://localhost` and `127.0.0.1` are allowed for development.
- `auth` is optional. `{"scheme": "bearer"}` sends `Authorization: Bearer <credential>`; add `"header"` to use another header. `{"scheme": "plain", "header": "X-Api-Key"}` sends the credential as-is and requires `header`.
- Operator config names no credential. With `auth` set, every integration on the sink must pick one of its organisation's secrets as its **Credential**.
- An invalid list stops Forage at startup.

`FORAGE_EVENT_DELIVERY_RETENTION_DAYS` (whole days, at least 1, default 30) sets how long terminal deliveries stay listed. Event sinks also need `DATABASE_URL`; without it they stay off and Forage logs a warning.

## Credentials

- An integration's `credential` is the name of one of its organisation's [secrets](organisation-secrets.md).
- Forage resolves it at send time with `SecretService/ResolveSecret`, as Forest's service account, for the integration's own organisation only.
- The purpose is `integration:<id>/delivery:<id>`, or `integration:<id>/test-delivery:<id>` for a test. It is recorded in the secret's audit trail.
- Values are not cached: every send is one resolve.
- `NotFound`, `PermissionDenied`, `Unauthenticated`, `FailedPrecondition` (Forest's secret store is off) and `InvalidArgument` from `ResolveSecret` fail the delivery: a retry cannot fix them.
- Any other error (Forest unreachable, a 10 s deadline exceeded, an internal error, including a stored value that fails authentication) is retried like a network error for up to 24 h.
