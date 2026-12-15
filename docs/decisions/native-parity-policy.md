---
type: Decision
title: Intake plans cannot be promoted
description: Proposed. Forest admits only a terminal reader plan on a quarantined destination. Neither approval nor a later policy change can turn that attempt into an apply.
resource: https://github.com/understory-io/forest/blob/main/apps/forest/crates/forest-server/src/scheduler.rs
tags: [terraform, policies, approvals, state]
status: draft
generated: { by: claude-code/openai-codex-gpt-6.3-astra, at: 2026-12-15T13:09:10Z }
---

**Parity answers “what would change?”, not “may this run?”.** An exact match can include a replacement the owner has explicitly forbidden. Two HubSpot plan-only previews even accepted approval clicks. Hiding the button is useful but cannot protect the state.

## Destination policy

Add a mandatory Forest destination policy, `intake_only`, managed by the organisation operator. This is a proposed server constraint, **not** a currently supported metadata key or [Rhai approval rule](/decisions/policy-decisions.md). A script can be in shadow mode, fail to human review or permit an override. A direct deploy need not reach a plan approval stage. None of those paths may weaken this constraint.

Enroll immutable organisation and destination IDs with one allowed project ID, environment ID, repository ID, protected ref, account map and revision. The names below are lookup keys for operator review, never a regex, tag or client claim. The first rollout is `understory` only.

| Project | Primary branch | Environment | Destination |
|---|---|---|---|
| infrastructure-data | data-dev | data-dev | data-dev |
| infrastructure-data | data | data | data-prod |
| infrastructure-platform | dev | dev | platform-dev |
| infrastructure-platform | prod | prod | platform-prod |
| infrastructure-finance | main | finance | finance |

Hold new work and drain existing jobs before changing the policy. Reject enrollment if a deploy, parked approval or foreign lock is outstanding. Do not remove that lock on the caller's behalf. Enroll before enabling any native path. Missing or unreadable policy, ambiguous identity, recreated destination, or a request by another project is a denial for an enrolled destination. A native intake request also requires positive enrollment. Unrelated destinations retain their existing behavior.

## Who refuses the transition

`forest-domain` owns the immutable purpose and a single hard transition rule. `forest-features` admission commands check all resolved targets before recording through `forest-pipeline`. Manual approval and override commands and the coordinator's automatic approval, retry and dispatch paths must call that rule. A coordinator sweep only schedules work. `plan_guard` checks saved-plan freshness and provenance; it cannot protect paths that never load a plan. The writer issuer must independently require the rule for direct deploys and all runner assignments. The state backend separately enforces the grant. `forest-server` wires these layers, not a second decision path.

A local native manifest is packaging, **not** hosted admission evidence. Neither a [speculative PR check](/decisions/pull-request-rollout-annotations.md) nor a verified engine grants an intake, trigger, approval or apply capability.

## One immutable attempt

1. **Admit.** Resolve one exact route from trusted repository evidence, not `commit_branch`. Pin the reviewed commit, source and module digests, provider lock, engine identity, input and grant versions, state version and policy revision. A nominated recovery commit needs its own operator attestation, not a branch wildcard. Even with a shared two-environment manifest, package one route and compare every resolved stage against it before creating an intent. Refuse mixed targets atomically. No first-enabled-pipeline fallback. For intake allow only an explicit operator request, one plan, no triggers, approvals, deploy, automatic promotion or downstream fan-out.
2. **Persist.** Save the server-assigned purpose `intake` and these pins as immutable facts on the release attempt, through the existing release write path. Do not infer purpose from a stage label, lack of deploy stage, mutable metadata or plan result. Bind jobs and saved artifacts to the full attempt ID. Treat legacy unclassified work on a quarantined destination as ineligible. A retry is a new reader attempt with fresh checks.
3. **Dispatch.** Recheck policy and purpose at claim and before credential resolution. Only the server acquires and releases the state lock through the existing execution and state gate (`StateGate`). Bind the read grant to the locked head, attempt, current lease and fence. Check those live on every backend read. Deny stale grants, writes, lock operations and force-unlock by the child. OpenTofu runs without its own lock, on the pinned backend only while the server holds that lock. Independently require verified phase-scoped read-only provider credentials: backend controls do not prevent cloud writes. Normal Forest workers may run reviewed roots only.
4. **Finish.** Under the same lease and lock check the state head again, compare the complete refresh by address and ordered actions with the reviewed baseline, and durably record pass, drift or failure. A partial refresh, deferred change, unexpected output, missing action or provider error cannot pass. Record only the value-free result for PR checks. A saved plan is as sensitive as state and has no deployment capability. Never publish plan bytes or raw errors. Release the owned lock and revoke the job grant **before** reporting a terminal result. No wait for approval and no lock after completion.
5. **Recover.** On cancellation, timeout or lost lease, fence the worker first. Recover only the matching lock using the stored owner, attempt and fence; retry cleanup idempotently. If ownership is uncertain, block new work and report cleanup pending, not success. A restarted coordinator finishes cleanup, never deploys. Supersession invalidates publication as well as dispatch.

Revoking intake access means closing the attempt's live grant at the state gate, not recalling a bearer or a provider session already delivered. [Operator state access](/decisions/operator-state-access.md) and administrative recovery RPCs are separate authorities outside this policy. Never use an operator credential for intake. Its expiry does not clear a lock. Keep independent writers frozen until reconciliation.

## Enforce twice, even after cutover

At intent creation and at every effect boundary use the stricter of the current destination restriction and the attempt's immutable purpose. Deny approval, automatic approval, override, force, direct deploy, replay, rollback, restore of a saved plan and writer issue for any intake attempt. Deny the whole request before effects if any target fails. This applies to CLI, API, scheduler, remote execution and already queued work. UI and notifications present a terminal **Parity only** result, never an approval action. Audit denied transitions using attempt, policy revision, actor and reason; never include credential or state values.

Keep intake bytes out of the deployable plan store. At restore and apply require a trusted server production record for a deploy-eligible plan made by **this exact attempt**, with matching purpose, route, state head, engine, digest and approval. Only successful job completion under the producer fence can create the record, never an upload or an approval. Copied bytes, a matching engine prefix, a new intent ID, retry or rebase cannot confer provenance. A new attempt must generate and approve its own plan.

Lifting quarantine requires an independently reviewed policy revision after parity and a drained queue. **Never upgrade an earlier attempt.** For Data dev the possible write-only input settlement requires a new proposal pinned to a fresh head. Its entire saved plan must be exactly one in-place update of `aws_secretsmanager_secret_version.canopy_stripe_ingest_env[0]`, not just a matching target flag. Require separate human approval and matching pinned inputs. No general writer grant follows from parity.

## Release evidence required

- Exercise all five routes and swapped branches, forged annotations, wrong project, multi-target pipelines, an unrelated project and a disabled policy store. Denials precede credentials and intent creation.
- Race policy changes with claim, supersession, approval and dispatch. Attempt manual, automatic, administrator and direct deploys, including uploading the old artifact under a different intent after quarantine is lifted. Assert no writer issue, state write or pending approval. Lose the lease before cleanup and verify stale reads fail while the server still owns the lock.
- A clean plan and an exactly expected replacement both finish without a lock. Inject mismatch, failed refresh, cancellation and process loss on each side of publication. Verify no false pass, no foreign unlock, and recovery without a second plan or deploy.

Until these checks pass on the deployed path, keep admission closed. A disabled pipeline alone is not enforcement.
