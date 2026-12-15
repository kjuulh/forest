---
type: Decision
title: Approvals reach the approver, and pull requests show their pipeline
description: A plan stage or approval policy waiting for a human is recorded as an approval on a mire stream with named approvers, which Forage delivers as a Slack DM and an opt-in daily digest, and a GitHub pull request carries one sticky comment showing what merging it would release and any approval its own releases are waiting for.
resource: https://github.com/understory-io/forest/blob/main/apps/forest/crates/forest-server/src/intent_coordinator.rs
tags: [approvals, notifications, slack, github, pipelines]
status: stable
generated: { by: claude-code/claude-opus-5-5, at: 2026-12-08T18:00:00Z }
---

**Today Forest records nothing when a release starts waiting for a human, and names nobody to ask. This decision records each wait as an approval on a mire stream, with the people to tell. Forage delivers it in two places. Approvers get a Slack DM, plus an opt-in daily digest. The pull request gets one comment that shows what merging it would release, and any approval its own releases are waiting for.** Requested by Kasper on 4 December 2026.

## Context

**Forest has two ways a release waits for a human:**
- **Plan approval.** A finished plan stage parks with `stage_states.approval_status = AWAITING_APPROVAL` on the release intent (`intent_coordinator.rs`). Any org member can approve or reject it. `approved_by` exists on the stage but is never written.
- **Approval policies.** A deploy stage waits on `policy_type = 'approval'` policies until `required_approvals` decisions exist (`check_approval_policies`). Those decisions do record who made them (`approval_decisions`).

Neither raises a notification or an org event when it starts waiting. `pipeline/stage_changed` only covers completed stages, and the notification types are annotated, started, succeeded and failed. The policy stack (#399, #402) records `require_human` decisions in shadow mode, after the coordinator pass and off its path.

**Slack today.** Forage DMs a release's author and posts to the project channel, through a `slack_user_links` link or, where the workspace enables it, a verified-email directory match.
- When the plan release succeeds, Forage re-renders those messages as "Plan for {env} needs approval" with a **Review plan** button.
- It also posts a thread reply: "Approval needed to deploy to {env} … Any member of {org} can approve."
- Both depend on the coordinator having parked the stage by the time Forage reads the release, so they race. There is nothing for approvers who aren't the author.

**GitHub today.**
- Forage's GitHub App mints tokens with `members: read` only, and nothing posts to GitHub.
- Forage has a signed webhook receiver that handles only `installation`.
- On `pull_request` runs, the shared release action passes `GITHUB_REF_NAME` and `GITHUB_SHA`, which are `N/merge` and the merge commit, and it passes no `--context-pr`.
- Nothing predicts which releases a branch would get before it is annotated.

## Decision

### Approvals are a Forest aggregate with named approvers

- **Stream.** A new aggregate, category `forest-approval`, one stream per wait:
  - `{intent}/plan/{stage}` for a plan stage;
  - `{intent}/policy/{environment}` for a deploy stage waiting on approval policies. Decisions are counted per intent and environment across that environment's approval policies, so one wait covers them all.

  Within one intent a plan stage parks at most once, and a re-plan is a new release with a new intent, so the stream id is the whole idempotency key. A stream holds a handful of events, so no snapshot is needed.
- **Events.**
  - `Requested { org, project, release, environment, kind, approvers, requested_at }`, where `approvers` holds resolved user ids.
  - `Approved { by, at }`, `Rejected { by, at }`, and `Closed { reason: superseded | stale | cancelled | finished, at }`.
  - An approval policy that needs several decisions also gets `DecisionCounted { by, count, required, at }`; it is approved when the count is reached.
- **Write sites.** Each event is saved in the same transaction as the state change it describes:
  - park: the coordinator, where it sets `AwaitingApproval`;
  - approve and reject: `grpc/release.rs`;
  - superseded and stale: `plan_guard.rs` (stale keeps `AwaitingApproval` and only sets `stale_by`, so it is closed explicitly);
  - the intent's cancel and finish paths, which close any approval still open;
  - an approval-policy wait: the coordinator, the first time `check_approval_policies` reports it, and resolved from the `approval_decisions` write.

  Saving in the same transaction, on a deterministic stream id, is what makes a repeat coordinator pass a no-op.
- **Announcement.** Each event is announced to durable subscribers as an org event with `resource_type = approval`, as integration events are. Forage reads the approval through a `GetApproval` RPC. The old `notifications` table isn't used: it has no recipient or idempotency key, and its feed shows a row to the author or to the whole org.
- **The record.** The stream is the audit trail of who approved what. The existing `approved_by` field on the stage is also filled, because readers already show it, and `rejected_by` is not added to the pre-mire intent JSON.
- **Approvers.** Plan stages and approval-policy configs get an optional `approvers` list of Forest usernames, plus the keyword `admins`.
  - Names are checked when the pipeline or policy is saved; an unknown name is rejected.
  - They resolve to user ids at park time, and `admins` means the org admins at that moment.
  - A listed user who is no longer a member is skipped.
  - **With no list, nothing is sent**, as today.
  - `approvers` decides who is *told*, not who *may* approve; any member still can. Restricting who may approve, including authors approving their own plans, is a separate decision for when policies are enforced.
- **Carrying the field.** `approvers` is part of the pipeline and policy definitions, which are still pre-mire. It is a deliberate exception: configuration that moves with them, not new runtime state. Step 1 carries it through the proto, CLI, org presets, Forage's pipeline editor and the Terraform provider. Clients that drop unknown stage fields would otherwise silently stop notifications, as already happened with `approval_policies`. The forest skill and docs are updated in the same change.
- **Policy shadow decisions** run after the pass that parks the stage, so v1 doesn't mention them in DMs. Once enforcement routes to humans, a route can name approvers the same way.

### Slack DM to approvers (Forage)

- **Recipients.** Each resolved approver with a Slack identity in that org's workspace gets one DM per approval: project, environment, kind (plan or policy), plan summary for plans, and who released it, with a **Review** link to Forage (link only, agreed with Kasper on 4 December 2026).
  - Identity comes from a `slack_user_links` link, or a directory match where the workspace enables it.
  - An approver with no identity is skipped, and that is logged.
  - The author already gets the release DM with **Review plan**, so an author who is also an approver gets no second DM.
- **Resolution.** On `Approved`, `Rejected` or `Closed`, the DM is edited in place: "Approved by kjuulh", "Rejected by …", "Superseded by a newer plan", "Cancelled".
- **The channel thread.** The "Approval needed" thread reply moves to `Requested`, so it no longer races the coordinator. The release DM and channel message keep their "needs approval" rendering.
- **Delivery state.** Delivery is recorded in Forest, not Forage: Forage calls `RecordApprovalNotification` after it sends a DM, with the Slack team, channel and message ts, so the edit finds it. Forest keeps one delivery per approval and recipient on a `forest-approval-notification` stream. Changed by Kasper on 8 December 2026, because Forage state belongs in Forest ([Persistence](/architecture/persistence.md)); it replaces recording on Forage's `forage-event-delivery` aggregate.
- **Age and rate.**
  - Events older than 24 hours are dropped, as for today's DMs. An approval that is still pending after that reaches people only through the digest and the PR comment.
  - A user gets at most 10 approval DMs an hour, counted from their deliveries. Beyond that, one "and N more waiting" message is sent, and edited as N grows.
- **Preference.** A new `release_awaiting_approval` type in the existing per-user preferences, on by default.
- **Buttons.** No Approve or Reject buttons in v1. They need a Slack interactivity endpoint with signed requests, a strong `slack_user_links` link (not a directory match), and an audited Forest RPC that only Forage's service account may call on a user's behalf. They come after approver restrictions.

### Daily digest (Forest decides, Forage delivers)

- **Scope.** One digest per user per org, sent through that org's Slack workspace. A user in two orgs gets two digests.
- **Settings.** Per user and org: `approval_digest: off | daily`, a local hour (default 09) and an IANA timezone (default `Europe/Copenhagen`). The default is off. It is set in Forage's notification settings and through the API, and stored in Forest on a `forest-approval-digest` stream `{org}/{user}` as `DigestConfigured`.
- **Scheduler.** A Forest component wakes every minute. For each enabled user whose local time is within their configured hour and who has no `DigestSent` for today's local date:
  - it lists their open approvals from the approval projection: `Requested` and not yet resolved, where they are a resolved approver;
  - it saves `DigestSent { local_date, approvals }` with optimistic concurrency, and the org event announcing it, in one unit of work.

  The stream version is what prevents a second send, even with two replicas or a crash; a `pg_try_advisory_xact_lock` only saves duplicate work. Enabling it after that hour starts the digest the next day.
- **Quiet when empty.** With nothing pending, `DigestSent` is still recorded with no approvals, and Forage sends nothing.
- **Delivery.** Forage renders one DM: each approval with how long it has waited and a link, oldest first, at most 20, then "and N more".
- **No Slack, no digest.** A user without a Slack identity in that workspace gets no digest; the scheduler skips them.

### Pull request shows its pipeline (Forage, GitHub App)

The following is the accepted 8 December scope. The proposed [PR rollout annotations](/decisions/pull-request-rollout-annotations.md) decision widens it to before/after routing, speculative plans, check runs and post-merge progress; those additions are not shipped by this document.

- **Surface: one sticky PR comment, edited in place.** It answers two questions on the PR: what happens when this merges, and is anything released from this PR waiting for approval. It does not follow the rollout after merge; Forage and Slack do that. **After merge, the comment is left as it was.**
- **Which project.** Repositories map to projects by the project's `git_url` metadata, looked up **only inside the Forest org that the GitHub App installation is bound to**. `git_url` is free-form and any project writer sets it, so a lookup across orgs would let one org's project comment on another org's repository. URLs are normalised before matching: ssh and https forms become `host/owner/repo`, lower-case, without `.git`.
- **Expected releases on merge.** A new Forest RPC, `PreviewRelease(project, branch, source_type, title?, author?, commit_message?)`, runs annotate's trigger matching and branch restriction against the PR's *base* branch, and returns a **list** of predicted releases: each trigger that would fire, with its pipeline (a `use_pipeline` trigger uses the project's single enabled pipeline) or its environments and destinations, and approvers resolved. Nothing is recorded.
  - The title and commit message on merge are the merge or squash commit's, not the PR's, and the annotating author isn't the PR's GitHub login. So Forage passes the base branch and `source_type` only, and a trigger with a title, author or commit-message pattern is listed as "depends on the merge commit", not as a non-match.
  - With nothing predicted, the comment says so: "When merged to `main`, nothing is released."
  - Example line: "When merged to `main`: plan dev → deploy dev → plan prod (approvers: @kjuulh) → deploy prod".
- **Pending approvals from this PR.** When an approval is `Requested` for a release annotated from this PR, the comment adds "waiting for approval: plan dev (approvers: @kjuulh)" with a link, and removes the line when it resolves.
  - A release belongs to a PR by `context_pr` together with its commit SHA being the PR's head SHA. There is no match on branch name alone, because a fork or a `main`→`prod` PR shares its branch name with unrelated releases.
  - `context_pr` is `owner/repo#N`. The shared release action starts passing it on `pull_request` runs, together with the head branch and head SHA rather than `N/merge` and the merge commit. That also fixes branch triggers on PR runs.
- **GitHub App.**
  - It adds `pull_requests: write`, `metadata: read` and the `pull_request` webhook event, which goes through Forage's existing signed receiver. The org owner must accept the new permissions.
  - Tokens are minted per call, scoped to the one repository and only the permissions that call needs.
  - The comment is found again by a hidden marker plus its stored id. The id is recorded on a Forage `forage-pr-comment` stream per `{installation}/{repo}#{n}`.
- **Opt-in.** Per project, as a Forest project setting, so Terraform can manage it. It is off until enabled, and first enabled on a test repository Kasper chooses.

### Who may call the new RPCs

All are authorised before the query (`grpc/authorize.rs`) and scoped to one org:
- `GetApproval` and the approvals list behind the digest and the PR comment: org members, who already see the same waits on release pages, and Forage's service account.
- `RecordApprovalNotification` and `ListApprovalNotifications`: Forage's service account only. They hold Slack channel and message references, which no person needs.
- `PreviewRelease`: org members and Forage's service account, for projects in that org only. It shows pipeline and approver names only to callers who can already see the project.

## Status

Accepted by Kasper on 8 December 2026.

**Built:** plan-stage and approval-policy approvals on the `forest-approval` stream (`domains/approval.rs`, `services/approvals.rs`).
- A deploy stage the coordinator holds back on approval policies is requested with `kind = policy`.
  - When it proceeds with its approvals met, it is approved by the last approving decision.
  - When it proceeds because its policy was disabled, retargeted or lowered first, it is closed as `waived`.
  - When the stage fails, is superseded or its intent ends, it is closed.
  - A rejecting decision never blocks or fails the stage, so a policy approval is never `rejected`; it stays open.
  - A wait nobody approves stays open as long as its intent is active, because approving it would still deploy. A newer release to the same environment does not end it today.
  - Policy decisions themselves stay in `approval_decisions`.
- The coordinator, approve and reject, and the plan guard's stale and superseded paths call `sync_plan_approvals` in their own transaction.
- Events: `Requested { kind, organisation, project, intent_id, stage_id, environment, release_slug, approvers, requested_at }`, `Approved`/`Rejected { by, by_user_id, at }` and `Closed { reason: superseded | stale | cancelled | finished | waived, at }`. `kind` is `plan` or `policy`, matching the `/plan/` or `/policy/` segment of the stream id.
- Approvals are projected to `approvals`. When an event is first saved, it is announced as an org event: `resource_type = approval`, `resource_id` = the stream id without its category, and `action` = `requested`, `approved`, `rejected` or `closed`. `metadata` carries `kind`, `intent_id`, `stage_id`, `environment`, and `by` or `reason`.
- A rebuild of `approvals` replays through the projection only and announces nothing.
- Approve now writes `approved_by`.
- `approvers` on plan stages and approval policies is stored with the pipeline and policy config and checked on save: members' usernames or `admins`; unknown, duplicate and blank names are refused where a person saves a pipeline, policy or org preset, not when a preset is materialised. It is carried through the proto, the CLI (`policy create|update --type approval --approver`), org presets, Forage's pipeline editor and policy forms, and the Terraform provider. `Requested.approvers` is resolved when the wait starts: from the release's plan stage (frozen when the release was created), or the union of the environment's enabled approval policies' `approvers`. It holds current members' user ids, and `admins` expands to the organisation's admins at that moment. It is never updated afterwards, so plans that parked before approvers were read (from #420 until #424) keep empty approvers and reach no one by DM.
- Plans already parked when this shipped are requested on their next coordinator pass, with `requested_at` set to that pass, not to when they parked. Forage delivery (step 2) must not treat that first burst as new.
- `ApprovalService` (`GetApproval`, `ListApprovals`) reads them, for org members and Forage's service account; the Approvals reference documents it and the org events.
- DM delivery is recorded on the `forest-approval-notification` stream, one stream per `{approval}/{recipient user id}` holding a single `Notified { organisation, approval_id, recipient_user_id, slack_team_id, slack_channel, slack_ts, at }`, and projected to `approval_notifications`. The first delivery wins. `RecordApprovalNotification` and `ListApprovalNotifications` are for service accounts only and announce nothing.
- `Approval` carries `author_user_id` and `author_attribution`, the release's author by the same rule as release notifications' personal recipient, read from the annotation when the approval is read. The first cut of the DM goes to that author (decided by Kasper on 8 December 2026), not to `approvers`.
- `CreateEventSubscription` takes `from_latest`, which starts a new durable subscription after the organisation's newest org event instead of at 0, so Forage's approval subscription does not replay history (including the burst of approvals requested when step 1 shipped).
- Forage follows approvals on a `forage-approvals` durable subscription (`resource_types = [approval]`, created with `from_latest`) in each organisation with a Slack bot. A `requested` event goes on only while the approval is open and its `requested_at` is at most 24 hours old; `approved`, `rejected` and `closed` go on whatever their age. It runs only when `FORAGE_APPROVAL_DM_USERS` lists Forest user ids, the only users an approval DM may reach; it is empty by default, so production sends nothing. Spec: `apps/forage/specs/features/020-approval-dms.md`.
- For an allow-listed author, Forage DMs "Approval needed" with a Review link through the release DM's routing (link or directory match, membership, workspace default), records it with `RecordApprovalNotification` (deleting its own message if another replica recorded first), and edits every recorded DM with `chat.update` when the approval resolves. The preference key is `release_awaiting_approval`, which Forest does not store yet, so it follows the workspace default. The "Approval needed" thread reply on the release DM is unchanged, so an author can be told twice about one plan.

**Planned order**, each a small PR that Kasper merges:
1. Forest: the `forest-approval` aggregate with its write sites and org events (built), approval-policy waits (built), `approvers` on plan stages and approval policies (carried through every client), and `GetApproval` (built).
2. Forage: approval DMs, the channel thread move, and the preference.
3. The digest: the Forest setting and scheduler, then Forage delivery.
4. Forest `PreviewRelease`, the GitHub App permission (Kasper accepts it), the sticky comment, and the shared action's `--context-pr` and head-SHA fix.

**Later:**
- Slack Approve and Reject buttons, after approver restrictions.
- The policy's shadow or enforced decision in the DM.
- A check run on the head commit.

No Slack message or GitHub comment goes to real users or repositories without Kasper's OK. Tests use a channel and repository he approves.

## Consequences

- **Named approvers.** Nobody new is told about a wait unless its stage or policy names approvers. Presets should set `approvers` on prod plan stages and approval policies.
- **Delivery gaps.** An approver without a Slack identity gets neither DM nor digest; they see the wait on the PR comment and in Forage.
- **Notifying is not authorising.** Until approver restrictions exist, any member can approve, and the DM says "you're listed as an approver", not "only you can approve".
- **Preview is only a prediction.** `PreviewRelease` predicts from today's triggers and can't evaluate patterns on the merge commit. A trigger or preset changed after the PR's last update makes the comment out of date; it is recomputed on each PR update, not after merge.
- **Digest timing.** The hour is evaluated in the user's timezone on every tick, so daylight saving is handled, except that an hour the switch skips sends nothing that day.
