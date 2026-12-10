# Approvals Reference

An approval is recorded each time a release waits for a human. Available on servers after v0.3.21.

## Kinds

| Kind | Waits when | Id |
|---|---|---|
| `plan` | A plan stage parks with `AWAITING_APPROVAL` | `<intent>/plan/<stage>` |
| `policy` | A deploy stage is held back by `approval` policies for its environment | `<intent>/policy/<environment>` |

## Status

| Status | Meaning |
|---|---|
| `open` | Still waiting |
| `approved` | Approved; `resolved_by` names who. A policy approval names the last approving decision |
| `rejected` | A plan was rejected. Policy approvals are never rejected: a rejecting decision leaves them open |
| `closed` | Ended without a decision; `close_reason` says why |

| `close_reason` | Meaning |
|---|---|
| `superseded` | A newer plan or release replaced it |
| `stale` | A newer plan exists for the destination; this plan can only be rejected |
| `cancelled` | The stage stopped waiting without a decision, for example a failed upstream stage |
| `finished` | The release intent ended while it waited |
| `waived` | The approval policy was disabled, retargeted or lowered before it was satisfied |

`author_user_id` is the release's author as a Forest user id, decided by the same rule as release notifications' personal recipient: the user who annotated the release, or the detected commit author through a GitHub identity or email linked to their Forest account. It is empty for a bot author, an author with no linked account, or a machine actor. `author_attribution` says how it was decided: `actor`, `github_id` or `email`. It can be empty while `author_user_id` is set, for an author linked before this was tracked, so decide on `author_user_id`. Both are read from the release when the approval is read, after v0.3.21.

`approvers` lists the user ids to tell. It is set once, when the wait starts, and never updated:

- A `plan` approval takes the release's plan stage `approvers`, as the pipeline stood when the release was created.
- A `policy` approval takes the union of the `approvers` of the environment's enabled approval policies at that moment.
- Names resolve to current members of the organisation, matched exactly. `admins` means the organisation's admins at that moment. A name that is not a current member is skipped.
- Empty tells nobody: a stage or policy that names no one, or an approval requested before approvers were read.

## ApprovalService

Both methods need Member access to `organisation`. App tokens read their own organisation; a service account may read any organisation. OAuth client tokens also need `releases:read`, which lets them see approver ids and who decided.

| Method | Request | Returns |
|---|---|---|
| `GetApproval` | `organisation`, `id` | One approval, or `NOT_FOUND` |
| `ListApprovals` | `organisation`, optional `project`, `open_only`, `approver_user_id`, `release_intent_ids`, `limit` (0 means 50, at most 200, negative is `INVALID_ARGUMENT`) | Newest first |

Timestamps are RFC 3339 strings. Unset fields are empty strings.

### Slack DM deliveries

Forage records each Slack DM it sends about an approval, so it can edit the message in place when the approval resolves. Both methods are for service accounts only; any other caller gets `PERMISSION_DENIED`. Available on servers after v0.3.21.

| Method | Request | Returns |
|---|---|---|
| `RecordApprovalNotification` | `organisation`, `approval_id`, `recipient_user_id`, `slack_team_id`, `slack_channel`, `slack_ts` | The stored delivery and `recorded` |
| `ListApprovalNotifications` | `organisation`, optional `approval_id`, `recipient_user_id`, `notified_since` (RFC 3339), `limit` (0 means 50, at most 200, negative is `INVALID_ARGUMENT`) | Newest first |

- One delivery is kept per approval and recipient. The first one wins: a repeat returns it unchanged with `recorded = false`. A caller that sent a second message (a retry after a crash, or two replicas) should delete its own when the returned `slack_ts` differs, because nothing will edit it.
- The approval must belong to `organisation`, else `NOT_FOUND`.
- The Slack fields are required and at most 64 bytes each.
- Recording a delivery announces no org event.

## Org events

Each change is announced once to durable event subscribers as an org event:

- `resource_type` is `approval`.
- `resource_id` is the approval id.
- `action` is `requested`, `approved`, `rejected` or `closed`.
- `metadata` carries `kind`, `intent_id`, `stage_id`, `environment`, `by` for decisions, and `reason` for `closed`.

Rebuilding the read model announces nothing.
