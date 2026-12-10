# 020 - Approval DMs

**Status**: merged (forest #427-#429). Off until `FORAGE_APPROVAL_DM_USERS` is set on a running task.
**Depends on**: 016 (org baseline notifications), 017 (Slack release messages). Forest records
each wait for a human as an approval (`ApprovalService`, `approval` org events) and keeps DM
delivery state (`RecordApprovalNotification`). Decision:
`docs/decisions/approval-notifications-and-pr-pipelines.md`.

## Problem

A release that parks for approval tells nobody new: the release DM and channel message race the
coordinator, and no one is told when a wait starts or how it ended. **When an approval is
requested, its release's author gets one Slack DM saying approval is needed, with a link to the
release; when the approval resolves, that DM is edited in place.**

## Behaviour

### 1. Gate
- R1.1 `FORAGE_APPROVAL_DM_USERS` is a comma-separated list of Forest user ids. Only those users
  are ever sent an approval DM: a request whose author is not listed (or has no author) is
  skipped in triage, before any handler sees it.
- R1.2 Unset or empty (the default), approval DMs are off: no subscription is created and nothing
  is read or sent. An entry that is not a UUID fails startup, whatever else is configured.
- R1.3 Approval DMs also need Forest's service account key and the integration store; without
  them they stay off with a warning.

### 2. Subscription
- R2.1 For each organisation with an enabled bot-token Slack integration (team id and access
  token set), Forage keeps a durable Forest subscription `forage-approvals` filtered to
  `resource_types = [approval]` and nothing else. Organisations are reconciled every 60 s.
- R2.2 Forage creates it with `from_latest`, so the organisation's history is never replayed.
  A subscription whose status or filters were changed is repaired in place, keeping its cursor.
- R2.3 Each event is acknowledged after it is handled. Forest being unavailable while handling
  it reconnects with backoff and the event is delivered again. An unacknowledged event holds back
  the organisation's later approval events, so a handler fails only for what a retry can fix.
- R2.4 Every Forage replica consumes the subscription, so each event can be handled more than
  once. The DM path must stay correct under that (R4.3).

### 3. Which events reach the DM
- R3.1 `requested`: Forage reads the approval with `GetApproval`. It goes on only if it is still
  `open`, its `requested_at` is at most 24 hours old (`MAX_DM_EVENT_AGE_SECS`), and its
  `author_user_id` is allow-listed (R1.1). An approval that is gone, no longer open, older, has
  an unreadable `requested_at`, or whose author is not allowed is skipped and logged.
- R3.2 `approved`, `rejected` and `closed`: Forage reads the approval and passes it on as
  resolved, whatever its age, since it only edits DMs already sent.
- R3.3 Other actions, other resource types and an approval of another organisation are ignored.

### 4. The DM
- R4.1 The recipient is the approval's `author_user_id` (already allow-listed by R3.1).
- R4.2 Slack identity, membership and preferences follow the release DM path (`route_person`,
  shared with `plan_direct_messages`): a `slack_user_links` link or, where the workspace enables
  it and the attribution is strong, a directory match. The preference key is
  `release_awaiting_approval`; Forest has no such preference yet, so it follows the workspace
  default (on). Only the first workspace that reaches the author is used, because Forest keeps one
  delivery per approval and recipient.
- R4.3 Before sending, Forage reads the approval's deliveries and sends nothing if the author has
  one. After sending it records the DM with `RecordApprovalNotification`, trying a failed call
  once more. If Forest keeps an earlier delivery (another replica won), Forage deletes its own
  message. If recording still fails, Forage reads the deliveries back: a delivery equal to its own
  means the record landed and the DM stays; otherwise it deletes its message and the event is
  retried. After a kept DM, Forage re-reads the approval and edits the DM at once if it resolved
  meanwhile.
- R4.4 The DM says "Approval needed", what waits (plan or deploy, environment, project), and links
  the release with a Review button. Names from Forest are escaped.
- R4.5 On resolution, every recorded delivery is edited with `chat.update` to say how it ended
  ("Approved by …", "Rejected by …", superseded, stale, cancelled, release ended, no longer needs
  approval), without the button. A resolution with no recorded delivery sends nothing.
- R4.6 Slack rate limits, transport errors and Slack's own internal errors are retried by
  redelivering the event; any other Slack error (for example `channel_not_found`,
  `message_not_found`) is logged and the event is acknowledged. Forest being unavailable for every
  workspace while routing the author, or the integration store failing, is retried too. A Slack
  directory lookup error is not retried, since it can be permanent (a revoked token, a missing
  scope); the author is skipped, as for release DMs. A retried request
  passes triage again, so it is dropped once it is 24 hours old.
- R4.7 Known gaps: a post that times out after Slack sent it leaves a DM Forest never records,
  which is never edited; a resolution keeps being retried while its error is retryable, with no
  age limit; `Retry-After` is not honoured beyond the reconnect backoff; a failed
  `slack_user_links` read counts as no link, so without directory mapping that DM is lost; if the
  second record attempt and the read-back both fail although Forest kept the record, the DM is
  deleted and the author has none.
- R4.8 The release notification's "Approval needed" thread reply stays as it is for now, so the
  author can be told twice about one plan: once in the release DM's thread, once by this DM.

## Tests
- Triage (R3) is pure and tested in `forage-core` against a fake approval source.
- The DM (R4) is tested in `forage-core` (`approval_dm_tests.rs`) against fake Forest, Slack and
  delivery stores; the Slack messenger is tested against the fake Slack server.
- Subscription ownership and `from_latest` (R2.1, R2.2), which organisations are followed, the
  gate's parsing (R1.1, R1.2) and handler dispatch (R2.3) have unit tests in `forage-server`.
- `forage-server` `approval_flow_tests.rs` runs the subscription consumer, triage and the DM
  together, over gRPC against an in-process Forest (`test_forest.rs`) and over HTTP against the
  fake Slack server. Forest's member lookup and the integration store are in-memory, and the
  reconnect loop and organisation reconcile are not run. Covered: a new subscription is created
  `from_latest`, and one with other filters or paused is repaired in place rather than recreated
  (R2.2); a request is matched through the Slack directory, DMed once even when a second request
  event arrives, recorded in Forest, and edited in place when approved or rejected (R4); an author
  off the allow-list (R1.1, R3.1) and a closed approval (R3.1) get nothing while their events are
  acknowledged; an event of another resource type is acknowledged without being handled (R2.3); a
  rate-limited DM leaves its event unacknowledged and is sent once when it is redelivered (R2.3,
  R4.6).
