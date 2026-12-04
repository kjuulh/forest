---
type: Decision
title: Approvals reach the approver, and pull requests show their pipeline
description: A stage parking for approval becomes a Forest notification that Forage turns into a Slack DM to its approvers and an opt-in daily digest, and a GitHub pull request carries one sticky comment showing the pipeline merging it would take and any approval its branch is waiting for.
resource: https://github.com/understory-io/forest/blob/main/apps/forest/crates/forest-server/src/intent_coordinator.rs
tags: [approvals, notifications, slack, github, pipelines]
status: draft
generated: { by: claude-code/claude-opus-5-5, at: 2026-12-04T12:00:00Z }
---

**Today a plan that parks for approval is silent: it raises no notification and no org event, and nobody is named as its approver. This decision makes "waiting for approval" an event that Forest records, names who can act on it, and lets Forage deliver it in two places. It goes to approvers as a Slack DM, plus an opt-in daily digest. It goes to the pull request as one comment that shows the pipeline merging it would take, and any approval its branch is waiting for.** Requested by Kasper on 4 December 2026.

## Context

**Approval today:**
- A parked plan stage is `stage_states.approval_status = AWAITING_APPROVAL` on the release intent.
- Nothing is written when a stage enters that state. The coordinator's `pipeline/stage_changed` org event only covers completed stages, and Forest's notification types are only annotated, started, succeeded and failed.
- Any org member can approve, and `approved_by` is never written.
- The policy stack (#399, #402) records `require_human` decisions in shadow mode, with no approver.

**Slack and GitHub today:**
- Forage already DMs a release's author on Slack. It resolves the author through `slack_user_links` or a verified-email directory match, and edits one message per release in place.
- Forage's GitHub App requests only `members: read`.
- Nothing posts to GitHub.
- The shared release action does not pass the PR number.
- Nothing resolves which pipeline a branch would get before it is annotated.

## Decision

### Shared: approval is an event with named approvers (Forest)

- **Notifications.** When the coordinator moves a stage to `AWAITING_APPROVAL`, it raises a new notification, `RELEASE_AWAITING_APPROVAL`. It is keyed by intent, stage and plan generation, so a re-plan is a new key and a repeat pass is a no-op. When that approval ends (approved, rejected, superseded, stale or cancelled), Forest raises `RELEASE_APPROVAL_RESOLVED` with the outcome and who acted.
- **Approval records.** Approve and reject now write `approved_by`/`rejected_by` on the stage.
- **Approvers.** A plan stage gets an optional `approvers` list of Forest usernames, plus the keyword `admins`. The notification carries the resolved list.
  - With no list, nothing is sent: no DM and no digest entry. That matches today, where a parked plan notifies nobody. Presets turn notification on by naming approvers.
  - Anyone who could approve before still can; `approvers` decides who is *told*, not who *may* approve.
  - Restricting who may approve, including stopping authors approving their own plans, is a separate decision for when policies are enforced.
- **Policy routes.** When the policy stack enforces `require_human`, its route may name approvers the same way. Until then, a shadow decision adds only a line to the message: "policy would require a human: <reason>".

### Slack DM to approvers (Forage)

- **Recipients.** Each resolved approver with a Slack identity gets one DM per parked stage.
  - The Slack identity comes from a `slack_user_links` link, or a verified-email directory match.
  - An approver with no Slack identity is skipped, and that is logged.
  - The DM says project, environment, plan summary (adds, changes and destroys, plus the policy's shadow decision) and who released it, with a **Review plan** link to Forage.
- **Resolution.** The DM is edited in place on `RESOLVED`: "Approved by kjuulh", "Superseded by a newer plan" or "Rejected". A re-plan therefore edits the old DM and sends one new DM; it never piles up.
- **De-duplication and rate.**
  - The delivery key is `approval:{intent}:{stage}:{generation}:{slack_user}`.
  - Notifications older than 24 hours are dropped, as for today's DMs.
  - A user gets at most 10 approval DMs an hour. Beyond that, the rest are folded into one "and N more waiting" message.
- **Preference.** A new `release_awaiting_approval` notification type in the existing per-user preferences: on by default for named approvers, and a user can turn it off.
- **Buttons.** v1 has no Approve or Reject buttons, only the link (agreed with Kasper on 4 December 2026). Approving from Slack would mean Forage approving *as* a user from a Slack click. That needs a Slack interactivity endpoint with signed requests, a strong `slack_user_links` link (not a directory match), and a Forest RPC that only Forage's service account may call "on behalf of" a user, audited. That is worth doing once approver restrictions exist, not before.

### Daily digest (Forest decides, Forage delivers)

- **Settings.** A per-user Forest setting: `approval_digest: off | daily`, a local hour (default 09) and an IANA timezone (default `Europe/Copenhagen`).
  - The default is off.
  - It is set in Forage's notification settings and through the API.
  - It is stored in Forest as a per-user `forest-approval-digest` mire stream (`DigestConfigured`), as Forage's state moves there.
- **Scheduler.** A Forest component wakes every minute. It takes one Postgres advisory lock, so a single replica works. It finds users whose local hour has started and who haven't had a digest today (a `DigestSent { local_date }` event on that stream; recording the same date twice is a no-op), lists their open approvals, and raises one `APPROVAL_DIGEST` notification if there are any.
- **Quiet when empty.** A day with nothing pending sends nothing, but still records `DigestSent`, so the user isn't checked again that day.
- **Delivery.** Forage renders the digest as one DM: each waiting approval with how long it has waited and a link, oldest first, at most 20, then "and N more".
- **What counts as waiting.** Only active, current approvals. Superseded and stale plans and finished intents are excluded.

### Pull request shows its pipeline (Forage, GitHub App)

- **Surface: one sticky PR comment, edited in place.** It answers two questions on the PR page: what will happen when this merges, and is anything from this branch waiting for approval. It does not track the rollout after merge; Forage and Slack do that.
- **Expected pipeline.** When a PR is opened, retargeted or updated in a repository mapped to a Forest project, the comment shows what merging into its base branch would release: "When merged to `main`, this releases through: plan dev → deploy dev → plan prod (approval: @kjuulh) → deploy prod".
  - Repositories map to projects by the project's `git_url` metadata.
  - The expected pipeline comes from a new Forest RPC, `PreviewRelease(project, branch, title?, author?)`. It runs the same trigger matching and branch restrictions as annotate against the PR's *base* branch, then returns the pipeline the matching trigger would use (or the trigger's environments) with approvers resolved. Nothing is recorded.
  - If nothing would fire on merge, the comment says so.
- **Pending approval for the current branch.** When a release of the PR's *head* branch parks for approval (a branch trigger, such as a preview environment), the comment adds "waiting for approval: plan dev (approvers: @kjuulh)" with a link to the plan, and removes the line when the approval is resolved.
  - Releases are matched to the PR by project and head branch, and by `--context-pr` when CI passes it.
  - The shared release action starts passing `--context-pr`. On `pull_request` runs it also passes the head branch and head SHA, not `N/merge` and the merge commit, which fixes branch triggers on PR runs.
- **After merge.** The comment is left as it was. A check run or a post-merge progress view can come later if wanted.
- **Permissions.** The GitHub App adds `pull_requests: write`, `metadata: read` and the `pull_request` webhook event.
  - The org owner must accept the new permissions.
  - Installation tokens are minted per call, with only the permissions that call needs.
  - The comment is found again by a hidden marker plus the stored comment id.
- **Opt-in.** Opt-in per project, set in Forest as a project setting, so Terraform can manage it. It is off until enabled, and first enabled on a test repository Kasper chooses.
- **Where state lives.** Forest holds the preview logic and which releases belong to a PR's branch. Forage holds GitHub credentials and the comment-id delivery state, as it does for Slack message references.

## Status

Proposed; nothing is built.

**Planned order**, each a small PR that Kasper merges:
1. Forest: the two approval notifications, `approved_by`, stage `approvers`, `PreviewRelease`.
2. Forage: approval DMs and their preference.
3. The digest: the Forest setting and scheduler, then Forage delivery.
4. The GitHub App permission (Kasper accepts it), then the sticky comment and the shared-action `--context-pr` fix.

**Later:**
- Slack Approve and Reject buttons, after approver restrictions.
- A check run on the head commit.

No Slack message or GitHub comment goes to real users or repositories without Kasper's OK. Tests use a channel and repository he approves.

## Consequences

- **Named approvers.** Nobody is told about a parked plan unless its stage names approvers. Presets should set `approvers` on prod plan stages.
- **Delivery gaps.** An approver without a Slack link or a verified email gets no DM; they still get the digest in Forage and the PR comment.
- **Notifying is not authorising.** `approvers` lists who gets notified, not who may approve. Until approver restrictions exist, any member can still approve, and the DM wording says "you're listed as an approver", not "only you can approve".
- **Preview is only a prediction.** `PreviewRelease` predicts from today's triggers. A trigger or preset changed between the PR's last update and its merge makes the comment out of date; it is recomputed on each PR update, not after merge.
- **Digest timing.** The digest runs on server time with per-user timezones. Daylight-saving shifts can move it by an hour on the switch day, and that's accepted.
