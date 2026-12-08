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

## Org events

Each change is announced once to durable event subscribers as an org event:

- `resource_type` is `approval`.
- `resource_id` is the approval id.
- `action` is `requested`, `approved`, `rejected` or `closed`.
- `metadata` carries `kind`, `intent_id`, `stage_id`, `environment`, `by` for decisions, and `reason` for `closed`.

Rebuilding the read model announces nothing.
