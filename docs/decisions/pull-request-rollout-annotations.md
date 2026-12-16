---
type: Decision
title: Pull requests show the resolved rollout and follow their plans and applies
description: Forest resolves the merge rollout and Forage keeps one GitHub check per PR revision and one sticky comment with plan summaries, approvals and apply outcomes.
resource: https://github.com/understory-io/forest/tree/main/apps/forage/crates/forage-core/src/integrations
tags: [github, pull-requests, pipelines, plans, approvals, security]
status: stable
generated: { by: claude-code/openai-codex-gpt-6.3-astra, at: 2026-12-16T09:41:00Z }
sources:
  - id: github-checks
    title: GitHub REST check runs
    resource: https://docs.github.com/en/rest/checks/runs
  - id: github-comments
    title: GitHub REST issue comments
    resource: https://docs.github.com/en/rest/issues/comments
  - id: terraform-ui
    title: Terraform machine-readable UI output
    resource: https://developer.hashicorp.com/terraform/internals/machine-readable-ui
---

**A PR should show Forest's resolved merge route, then follow that PR's actual release. GitHub receives only a safe projection; Forest remains the authority for plans, approvals and state.** Requested and approved by Kasper on 15 December 2026 through tf-restore-orchestrator. This records the broader design. For supported behavior, see the [integration events reference](../../apps/forest/docs/docs/reference/integration-events.md).

The one-PR HubSpot pilot and its GitHub Actions OIDC provenance design are retired. Forage publishes through the organisation's connected GitHub installation, with no separate repository or PR enrollment.

## Existing foundations and changed scope

The accepted [approval and PR decision](/decisions/approval-notifications-and-pr-pipelines.md) proposed a sticky comment that stops at merge and deferred check runs. This decision replaces only that PR scope: checks, speculative plans, before/after routing and post-merge progress are included. Approval DMs and digest scope do not change.

At source revision `040206e0c6a549aaf018f0b864ffb3a9083f834f`:
- Annotate evaluates every matching trigger and branch restriction (`apps/forest/crates/forest-server/src/grpc/release.rs`, `services/trigger_aggregate.rs`). Presets materialize project triggers, pipelines and policies (`services/org_rules.rs`); project overrides win. There is no complete read-only merge-route preview to call today.
- Forage owns organisation GitHub installation bindings and the signed webhook receiver (`apps/forage/crates/forage-server/src/routes/org_connections.rs`), with integration records/rules in `forage-core/src/integrations`. Extend these, not a second notifier or a service-specific GitHub Action.
- Approval events and exact intent/stage reads exist. Deployment integration events intentionally exclude plans and infrastructure-only changes, so they cannot drive this feature alone. Follow [transactional display notices](/decisions/release-intent-display-notices.md), authoritative exact reads and approval events; NATS only wakes a durable reconciler.
- New durable state belongs in Forest's Mire aggregates/projections, not new Forage tables; follow [Persistence](/architecture/persistence.md) and the [layer layout](/architecture/layout.md).

## Decision: one resolver for prediction and execution

Extract a read-only effective-release resolver from the live path, and make live release creation and preview call it. Do not reproduce trigger or policy logic in Forage or in a Rhai notification mapping. Preserve annotate's best-effort metadata sync. [Project updates commit metadata and preset changes together](/decisions/update-project-presets.md), so a sync that fails validation or materialization leaves the previous configuration in place. The fallback is the registered facts at evaluation time, not necessarily the candidate route. Record the sync outcome and actual effective-config fingerprint on the release; preview explicitly shows the registered fallback alongside the candidate route.

Inputs are organisation/project, target branch, a pinned project manifest, current preset/materialization/override revisions, destinations, branch policies and release metadata. Resolve all matching triggers, then environment/destination selectors, pipelines, stage dependency order and approval gates. Preserve parallel stages as a DAG, rather than invent a serial order. Non-pipeline triggers still show their selected environments/destinations.

For every PR, resolve both the base `forest.cue` and the **candidate merge tree**, not the head tree alone, against the same target branch and server configuration snapshot. Show changed tags/presets, routes and stages as before/after; do not dump the manifest. A merge conflict or unavailable candidate is “preview unavailable”, not zero rollout. Evaluate CUE with bounded, isolated, credential-free inputs, not arbitrary PR render commands. Previewing a tag change simulates preset reconciliation without mutating tags/materializations. Share its ownership, cleanup, collision and absent-versus-present metadata replacement rules; a union of matching presets is wrong. Show when the current registered config differs from the base tree.

Preset membership uses one shared project selector over name, inclusions and exclusions, exact string-valued metadata and all required tags. Evaluate it against each pinned metadata replacement, not a union of old and proposed tags. Membership alone does not establish a materialized trigger, policy or pipeline: ownership and cleanup still decide the effective resources.

The result names trigger, preset/override provenance, environment, destination, pipeline, ordered/dependent stages and approval mode. Preserve live selection semantics: `use_pipeline` currently picks the first enabled pipeline by name, and multiple triggers can coalesce into one active pipeline intent; do not promise a distinct intent per match. Include disabled pipelines/triggers, missing pipelines, branch-policy refusals, empty selection and **no trigger matches**, with reasons. Distinguish trigger preflight from stage-time branch/soak/approval gates, and policy shadow decisions from enforced gates; this refactor does not silently strengthen or weaken execution policy. Designated notification recipients are not necessarily the authorised approvers. Decisions needing plan facts remain conditional until the plan exists.

Unknown future squash/merge commit title, message or release actor must not become a false non-match: triggers depending on those fields are **conditional**, showing the missing inputs. CI source type comes from the registered release workflow, not an assumed PR author. With no registered source, say unknown. “Exactly” means the resolver's result for the displayed immutable inputs, not a promise about future config or merge metadata. Show head/base SHAs and resolution time. Re-resolve on PR edits/retargeting, base pushes and relevant preset/policy/destination changes; an unresolved or stale preview never says “no rollout”.

The shared trigger matcher distinguishes a known absent field from a fact not yet known at merge. Pending fields are listed only if every other field can still match; a known mismatch or invalid pattern rules out the trigger. Preview reads report disabled triggers and invalid field names without echoing regex text or inputs. Live release matching retains the same field order, first failure and invalid-pattern warning, and still selects enabled triggers only.

For a direct release, the shared domain selector narrows organisation-scoped candidates using the deployment declaration. Explicit names are all-or-nothing and may override an otherwise nonmatching declaration; implicit environment selection uses declared name/type selectors, then the existing rendered-type fallback for undeclared environments. Live callers keep their destination reads, warnings and release writes. A preview must supply the declaration from each pinned manifest and candidates from the same registered snapshot; trigger target names alone do not prove a resolved destination.

Example: `merge to data-dev → trigger deploy-data-dev → pipeline data-dev → plan-data-dev (human approval; notified: kjuulh) → deploy-data-dev`. A disabled pipeline says `no rollout: pipeline disabled`; a conditional route says why it is conditional.

## Decision: check plus sticky comment

Forage maintains one App-owned sticky comment per repository/PR, covering every mapped Forest project, and one active `Forest / PR #<number> rollout` check per head/lifecycle generation. Output labels its target branch; two PRs sharing a SHA have different check names, not falsely PR-scoped results under one shared name. Check IDs remain tied to head SHA; merge correlation adds the actual merge/release SHA. Both surfaces use the same sanitised model. The check is informational, not a required merge check. Fork/unavailable head checks fall back to the permitted safe comment, not a promise to create a base-repository check on a foreign SHA. No review-inline annotations or plan bodies.

The comment covers three kinds of facts:
1. **Merge route:** current resolved route and before/after changes, including explicit disabled/no-match/conditional outcomes.
2. **Plans and progress:** one row per project, environment, destination, exact intent and stage, with counts, approval and apply state. Terraform roots get a speculative plan on open/update when trusted; services always get routing and later actual release progress, without fake Terraform counts for other destination types.
3. **Result:** release slug, applied Forest state version and Terraform serial, and authenticated Forest links. State identifiers must be the versions written by this execution, not whichever state happens to be latest later. Multiple roots/destinations have separate receipts. If apply or its state receipt is unknown/interrupted, say so, not “applied”.

Plan summary: `Plan: X to import, Y to add, Z to change, W to destroy`, plus an explicit **REPLACE** count. Import is independent (an imported resource can also change); add/destroy counts retain Terraform's native semantics, including replacement legs, with replacements also called out separately. These columns are not additive unique-resource totals. Derive counts from structured plan JSON, not regexes over terminal output. GitHub Markdown has no arbitrary text colours: colour-coded action badges and labelled `diff` lines provide supported colour, with textual **DESTROY / REPLACE** warnings so colour is never the only signal. Fold changed addresses into `<details>` groups by action. Cap at 100 displayed addresses and 32 KiB total Markdown; counts cover the full plan and truncation links to Forest.

A successful apply shows `Apply complete!` with actual counts. Add a producer contract: parse the engine's versioned machine-readable apply stream, accepting only allowlisted count/action fields from `change_summary` with `operation=apply` and completed resource/import events, never `@message`, diagnostics, IDs or outputs.[^terraform-ui] Reject unsupported schemas; do not infer missing import counts from the plan. At each backend state commit, atomically record a value-free receipt `{execution, fence, destination, root, state_version, serial, write_sequence}` bound to the scoped job credential. A fenced terminal result reconciles those receipts with completed apply counts before publication. Multiple writes retain order and distinguish apply from subsequent refresh. No-op/no-write reports “no new state version” with its pinned starting version; failed/partial writes remain explicitly partial, and a lost/unbound receipt is unknown. A later latest-state lookup or planned counts can never fill the gap.

Complete the check as soon as the preview finishes: ready is `success`, failed is `failure`, unavailable or stale is `neutral`. A preview success does not establish a deployment. Link both surfaces to the exact run. After merge update the latest check in place: on an already completed check publish interim progress as `neutral`, changing the title and summary without reopening the check. Once the release is known link to that run. Never approve from GitHub. Final outcomes are `success` for deployed, `failure` for failed or rejected, `neutral` for no rollout and `cancelled` for cancellation or supersession. Do not set Checks' reserved `stale` conclusion.[^github-checks]

A new head cancels the old preview and marks its check/plan stale. The sticky comment switches revision; late old events cannot overwrite it. On merge, update that same comment and active check through actual planning, approval, apply and finish. Closing unmerged cancels previews. Reopening or re-requesting a terminal check starts a new lifecycle/attempt generation, revalidates trust/head and creates a new active check rather than reopening the completed one; the sticky comment ID stays unchanged. Final comments do not attach later independent releases to the PR.

## Decision: safe speculative plans and publication

A PR plan is a dedicated **plan-only preview execution**, pinned to candidate/base and a state version. It cannot create a deploy intent, dispatch apply, obtain deploy credentials, sync tags, run merge triggers, create state bindings, acquire active-state writer leases or publish refreshed active state. The ordinary plan/drift wrapper is not reused as-is: it creates bindings, clears locks and has writable backend wiring. Use lookup-only state resolution and an immutable snapshot, with no active lock-table mutations; absent/ambiguous state is unavailable, never an empty-state plan. Replanning after merge uses current state and normal approval; a preview is never promoted into the apply-plan store. Superseded jobs are fenced and state movement marks the preview stale. Full details use separately authorised, expiring preview storage, not the active apply store.

Opt-in requires a trusted repository, a configured GitHub source and a trusted commit/actor policy. No privileged `pull_request_target` checkout. Forks, unknown repositories, untrusted authors or unreviewed privilege-changing code get no plan job, provider credentials or state. Same-repository code can exfiltrate through providers and data sources: isolation alone is not trust. Use phase-approved, destination-scoped credentials, normally read-only for plans and never shared with apply. Provider environment authentication and ephemeral variables keep tokens out of saved plans. An untrusted pull request gets only independently public-safe routing or a generic “preview requires trust”.

Create a typed, value-free publication summary in Forest and make it the only plan input accepted by the GitHub renderer:
- Counts, action kinds, safe/redacted addresses, exact stage/intent IDs, stable error codes, approval audit identity and authenticated links only.
- Never `before`/`after` values, outputs, import IDs, provider diagnostics, raw stdout/stderr, plan text, secrets, state bodies, resource attributes or arbitrary failure messages. “Plan failed; inspect Forest” plus a safe error category satisfies the failure summary when no safe message exists.
- Address strings are data too: Terraform `for_each` keys and import-derived IDs can contain secrets even when Terraform marks nothing sensitive. Existing policy-plan and change-evidence reducers retain raw addresses and are **not export-safe**. Replace string instance keys with stable opaque digests; if other address segments cannot be established safe, hash or omit them, or publish counts only. Key fingerprints per organisation to resist dictionary disclosure. Never include a raw identifier beside its digest. Import-only no-op actions remain in the summary.
- Escape all Markdown/HTML and suppress mentions from untrusted names, titles and addresses. Links are built from configured GitHub/Forest origins and typed IDs, never a URL supplied in a plan or PR text. Plan-detail links remain behind Forest auth; approving the App is not permission to publicise a project's data.
- Enable publication only when the Forest org owner confirms repository readers are permitted to see the summary, route and approver labels. Membership of a GitHub installation is not that consent.

Publication safety is tested before a byte reaches the outbox, events or GitHub logs. Golden fixtures contain sentinel secret-valued import IDs, sensitive attributes, token-like/string-key addresses, diagnostics, mentions and Markdown injection; assert absence in the complete comment, check payload and stored delivery events. Full plans remain under Forest's authenticated custody and its approved storage/retention policy.

## Decision: installation-bound auth and durable edits

Use the organisation's GitHub App installation. Its private key and webhook secret never go to jobs. Bind repository **numeric ID** and installation to the Forest organisation before looking up `git_url` mappings within that organisation. Normalise ssh/https names but do not use a free-form URL, branch or PR number as global authority. One repository can map to multiple projects.

Repository permissions:

| Permission | Access | Purpose |
| --- | --- | --- |
| Checks | Read and write | Create, reconcile and update check runs |
| Pull requests | Read and write | Read PR metadata and create/edit the PR's issue comment |
| Contents | Read-only | Read pinned base/head manifests and commit identity |
| Metadata | Read-only | Mandatory repository identity/access |

PR comments use the Issues comment API, which accepts `pull_requests: write`; do not additionally request `issues: write`.[^github-comments] No contents write, Actions write, commit-status write, administration or new organisation permissions. Existing membership-read access used elsewhere is unchanged. Subscribe to `pull_request` (opened, synchronize, reopened, edited, ready_for_review, closed), `push` (base changes) and `check_run` (rerequested, our App only); retain installation lifecycle events. Re-requests repeat the same trust checks, never authorise an apply. Installation tokens are short-lived, repository-ID-scoped and request only each operation's required permissions.

The existing signed receiver verifies signatures before parsing. Before returning success, durably record a deduplicated safe observation/invalidation under the installation and delivery ID; raw webhook bodies do not enter events. Re-fetch authoritative metadata rather than trust ordering. On opt-in/reconnect and a persisted periodic scan (default 60 seconds, rate-limited), enumerate open PRs and compare base/head and effective-config fingerprints, including presets/policies/destinations; scan merged PRs pending release association too. This catches missed webhooks and config changes without relying on ephemeral NATS. Persist scan cursors and pending work; recheck current binding/trust/consent immediately before execution and publication, regardless of webhook freshness.

**Every project (16 December 2026, Kasper).** Forage follows Forest's release, approval and pipeline events and publishes a release on its pull request. A pull request with no Forest release gets nothing. Nothing in Forage's configuration names a repository, a pull request or a destination. For status display, Forage accepts Forest's recorded commit and repository when the repository belongs to the installation's account and GitHub confirms the pull request. This does not attest artifact contents or grant permission to release or approve.

- Any release is published on the one pull request GitHub confirms merged as exactly its recorded commit, as one row per pipeline stage with its state. A commit several pull requests claim and a direct push stay unlinked.
- A destination with `forest_github_source` additionally gets its proposed release on the pull request Forest admitted it for, while GitHub reports that head open and it is the newest proposal, and Plan → Approval → Deploy with counts after merge.
- Outside the resource excerpt, publication is value-free: counts, stage states and authenticated links; no addresses, logs or diagnostics, and a failure names only its fixed category. The redacted resource excerpt is on for every GitHub source destination (Kasper, 16 December 2026, for the private infrastructure repositories), under the pilot's limits and masking; an owner opts a destination out with `forest_pr_plan_excerpt = "false"`. This replaces the HubSpot-only exception.
- A release also appears on its recorded commit, as CI jobs do (Kasper, 16 December 2026): one check run per environment, `action_required` while a plan waits for approval, and one GitHub deployment per environment with the release as its link. This needs no pull request. Approval stays in Forest; the check only links there.
- Each project has its own check and sticky comment on a pull request; this replaces one comment covering every mapped project. The check stays open while any stage runs or waits and completes once with the final outcome. There is no periodic repair yet: a missed event is corrected by the release's next event.

Never substitute a speculative result, raw plan output or a different attempt for missing release facts.

Forest persists a Mire annotation aggregate per installation/repository/PR, containing revision/cursor, desired payload hash, check/comment IDs and delivery outcomes; no credentials or raw plans. Snapshot it because a long-lived PR can receive unbounded updates. Forage is the GitHub effect adapter and uses this state through authorised, organisation-scoped APIs, as approval-DM delivery does. New logic belongs in the layer crates, not new `forest-server/src` modules. A lease/fence serialises effects per PR; acknowledge input events only after desired state is durable. Project/display notices cause authoritative re-reads, not blind status patches.

Comment identity combines stored ID, a versioned hidden marker and verified App authorship/repository/PR. On uncertain create, reconcile before retrying: find the exact App marker or check `external_id`, then adopt the matching object. Never edit a user's forged marker. One active writer keeps the comment ID across replans and skips unchanged payload hashes. GitHub has no exactly-once create: temporary duplicates remain possible. Reconciliation deletes extra App-owned **comments** only; duplicate checks are retained but cancelled/superseded because Checks has no delete-run endpoint. Do not claim a local unique row prevents remote duplicates. Fence generations and re-read after stale in-flight requests so current payload is repaired.

Forest's publication stream key includes organisation, installation, repository and PR number. Capture its cursor before an authoritative read: a stale read cannot rewind a newer head or desired payload. An accepted read advances the cursor even when its values are unchanged; it does not schedule another provider write. Opening a new head, reopening or re-requesting a verified terminal check rotates the check generation; closing or merging the same head preserves it. A retired-check record belongs in the durable effect projection even when an ambiguous call left no check ID. Comment and check delivery have independent fences bound to the full stream key; reclaiming or retiring either claim blocks acknowledgement of the old write. The snapshot keeps only the active revision, hashes, provider IDs and fixed outcome categories. The controller still owns the single-writer lease, durable input and effect projections, trust checks and periodic repair; a claim fence rejects an old acknowledgement but cannot prevent an already-sent GitHub request.

GitHub outages/rate limits never fail or retry a deployment. Persist pending delivery, respect primary/secondary limits and `Retry-After`, back off transient failures with jitter and a deadline per call. Permission errors, suspended/uninstalled Apps and missing access pause delivery with an operator-visible reason; do not fall back to a PAT. Revoked bindings stop publication and credential resolution. A failed render/redaction fails closed, leaving a generic safe status and Forest link. Reconnection rebuilds desired state from durable facts rather than a lossy human notification feed.

## Rollout and proof

Scope of design verification:
1. Shared effective resolver and read-only route preview; parity fixtures for real release/preview, preset overrides, changed tags, branch denials, multiple/disabled/no-match/conditional routes and stage DAGs.
2. Public-safe structured plan/apply summaries, including imports/replacements and exact state receipts, plus a trusted plan-only preview path. Negative fixtures prove no raw data reaches publication and no preview can dispatch an apply.
3. Forest-owned annotation state and installation-bound Forage adapter; deterministic fake-GitHub tests cover two orgs, two projects, retries, rate limits, ambiguous creates, lost leases, deleted comments and out-of-order heads/events.
4. Check/comment rendering and live stage/approval reconciliation. Cover authorisation versus notification and approval, rejection and supersession. An isolated deployment verifies per-execution state version and serial; this design does not authorise a production apply.

Live verification uses a test repository with a connected installation and a configured GitHub source. Confirm the proposed plan links to its Forest run, a new head supersedes the old one without changing the sticky comment ID, and after merge the comment follows the independently planned release. A fork or untrusted PR receives no plan job or secret. Local tests alone do not prove live GitHub delivery.

[^github-checks]: GitHub Checks REST reference: check runs are SHA-bound; `waiting` is Actions-only and `stale` cannot be set by an App.
[^github-comments]: GitHub REST issue comments: PR comments share the Issues API; Pull requests write is sufficient for PR comment creation/update.
[^terraform-ui]: Terraform machine-readable UI reference, `change_summary` and resource progress. Observed locally on 15 December 2026 with credential-free `terraform_data` fixtures: OpenTofu 1.13.11 emits UI 1.2, one terminal `change_summary` with `operation=apply` on success, and separate `delete` and `create` completions for a replacement. Import-only apply emits no resource completion hook; the successful apply summary supplies imports, not the plan. A failed provisioner emits `apply_errored` and no final counts. The disabled reducer accepts only this proven engine/UI pair. It requires successful exit and reconciles mutation completions with the final summary; it does not bind state receipts or publish.
