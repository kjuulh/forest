# 020 - Approval DMs

**Status**: in progress (`feat/approval-dm-subscription`, then the DM itself); not deployed.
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

### 4. The DM (next PR)
- R4.1 The recipient is the approval's `author_user_id` (already allow-listed by R3.1).
- R4.2 Slack identity, membership and personal preferences follow the release DM path
  (`plan_direct_messages`): a `slack_user_links` link or, where the workspace enables it, a
  directory match.
- R4.3 Before sending, Forage checks `ListApprovalNotifications` for a delivery to that recipient;
  after sending it records one with `RecordApprovalNotification`. When Forest returns an earlier
  delivery with another ts, Forage deletes its own message.
- R4.4 On resolution, every recorded delivery for the approval is edited with `chat.update`.
- R4.5 The release notification's "Approval needed" thread reply stays as it is for now, so the
  author can be told twice about one plan.

## Tests
- Triage (R3) is pure and tested in `forage-core` against a fake approval source.
- Subscription ownership and `from_latest` (R2.1, R2.2), which organisations are followed, the
  gate's parsing (R1.1, R1.2) and handler dispatch (R2.3) have unit tests in `forage-server`.
  Repair and the stream loop are shared with the integration-event ingester and not unit tested.
