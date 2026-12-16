# Release Intent Reads

`forest.v1.ReleaseIntentService` is a read-only API on the Forest RPC address,
served to clients over native gRPC. It uses the same credentials as other Forest RPCs. App credentials scoped
by permission need `releases:read`. Reads of another organisation's intents
return not found.

| Method | Selection | Result |
|---|---|---|
| `GetReleaseIntent` | Organisation and full intent UUID, or 8–31 hex digits of the UUID. Optionally constrain to a project. | One attempt. A prefix with more than one match is refused. |
| `ListReleaseIntents` | Slug, project and artifact UUID, project, or organisation. A slug supplies its organisation and project when omitted; supplied names must match. | Attempts newest first; UUID breaks ties between equal creation times. |

List sends 50 summaries by default and at most 100. Pass `next_page_token` as
`page_token` with the same selection to continue. Pages reflect current
records, not a snapshot. An empty continuation means there are no more results.

An exact result includes the annotation if retained and up to 50 stages and
50 steps. To continue a child collection, send its token with the full UUID
and the same scope. Stages are ordered by stage ID; steps by queue time and
step UUID. The API refuses oversized details rather than returning an
incomplete result without a continuation.
The release lookup pool uses at most four connections per server, with a
one-second acquire timeout and a three-second SQL statement limit. Live
policy explanations use the existing server pool and share the full RPC
deadline (five seconds by default, capped at ten seconds).

The legacy `GetReleaseIntentStates` RPC, its organisation-wide 50-attempt
limit and its project-wide history semantics have not changed. Neither method
runs or approves a release.

## Proposed releases in Forage

After v0.3.24, Forage displays a **Proposed** badge in the release graph and
on the release detail page. The badge means the persisted release annotation
contains `forest_pr_preview`; the marker value and the current pipeline do
not affect it. A completed plan shows **Plan complete**, not **Plan approved**.
Legacy approval state does not prompt for approval. The plan remains readable,
but the release graph and detail page omit approval actions, including admin
bypass, and the detail page omits the deploy form.
