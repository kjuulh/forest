---
type: Decision
title: Policies decide releases as Rhai scripts, at approval gates and as pipeline stages
description: A policy is a sandboxed Rhai script over a redacted plan and release metadata that returns approve, require_human, deny or a declared route; the plan-approval gate and a pipeline policy stage run the same policies, fail safe to a human, are audited, and start in shadow mode.
resource: https://github.com/understory-io/forest/blob/main/apps/forest/crates/forest-policy/src/lib.rs
tags: [policies, approvals, pipelines, rhai]
status: draft
generated: { by: claude-code/claude-opus-5-5, at: 2026-12-03T20:05:00Z }
---

**A policy is a pure function from a release's facts to a decision. The plan-approval gate and a pipeline `policy` stage are two call sites of the same function, with the same inputs, outcomes, limits, audit record and shadow mode.** Requested by Kasper on 3 December 2026: approval logic as code (auto-approve image-only diffs, deny destroys), usable as a pipeline stage, and pipelines that can route a release between environments or refuse it with a reason.

## Context

Plan approval is a boolean today: a plan stage auto-approves or parks for a human. Pipelines are a DAG of `deploy`, `plan`, `wait` and `gate` stages with no conditional edge. Policies are four fixed guardrail types. Image-only prod releases wait for a human to approve a plan anyone could judge mechanically: shiitake's prod approvals waited 2 to 4 minutes when someone was watching and hours when not. Forage already runs sandboxed Rhai for event-sink mappings ([integration events](/decisions/integration-events.md)).

## Decision

- **Script and identity.** A policy is a named Rhai script; every evaluation records its name, version and sha256.
- **Input is deterministic.** One constant, `release`: organisation, project, environment, destinations, branch, commit, source type, annotator, image moves, the stage (`approval` or `stage`), the routes a stage declares, and the plan. No clock, network, environment, files or earlier releases.
- **The plan is reduced before anything sees it.** `terraform show -json` holds sensitive values in plaintext, so only the reduced form is stored, shown or passed to a script. It carries each changed resource's address, type, actions and the *names* of changed attributes, never their values, except an allowlist of scalars (`family` on ECS task definitions, `task_definition` on ECS services, `image_uri` on Lambda functions), which become `(sensitive)` under any sensitivity marker. ECS container definitions are reduced to each container's image plus the names of other fields that changed; repeated container names make the change opaque. A denylist of secret-prone names was rejected in review: too many resources hold secrets in attributes no list anticipates.
- **`image_only` is computed, strictly.** True only when every change is an ECS task definition whose containers differ only in image; an ECS service whose only change is `task_definition`, known after apply, from a revision of a family whose task definition in the same plan moved only images, and whose configured `task_definition` expression references only that task definition's `.arn` (read from the plan's `configuration`; a constant, or a reference to another attribute or resource, is not image-only, but see the limitation below); or a Lambda function whose only change is `image_uri`. Any create, delete, unrecognised action (such as `forget`), other attribute, other resource type, or an empty plan makes it false. A destination with several roots is image-only only when every root that changes something is.
- **Outcomes.** `approve`, `require_human`, `deny`, and at a policy stage `route` to one of the routes the stage declares. An error, a timeout, a limit, no decision, an unknown outcome or an undeclared route is `require_human`; nothing defaults to `approve`.
- **Combining.** Strictest wins: deny, then require_human, then route or approve; differing routes need a human.
- **Sandbox.** 32 KB scripts, 100 000 operations, 50 ms, call depth 32, 64 KB strings, 1 000-entry collections, no modules, no `eval`, no clock, strict variables; only the registered helpers produce a decision, so a map shaped like one is not accepted; `print` output kept (50 lines).
- **Placement.** v1 is org policies only, kept with the org presets and selected by tags. Project policies that can only tighten come later. An org admin may override a deny; the override is audited.
- **Rollout.** Every policy attachment starts in shadow mode: evaluated and recorded, not acted on. Enforcing a policy that can approve prod plans needs Kasper's sign-off, per project.

## Status

Built: the `forest-policy` crate (reduction, `image_only`, engine, outcomes, combine, fixtures); the reduced plan recorded per release when a plan stage saves it; org policy storage: the `forest-policy-script` stream (each publish compiled first, versioned, sha256-hashed, identical content a no-op, retire keeps versions readable), its `policy_scripts` and `policy_script_versions` projections, `PolicyScriptService` (publish and retire need org admin, list and get org member) and `forest policy publish|list|show|retire|test`, where `test` runs fixtures locally *(this change)*. Not built: evaluating a stored policy against a release (nothing reads them yet), audit events, the `approval_policies` field on plan stages, the `policy` stage type with routes, the org-preset wiring.

## Consequences

- Stale or superseded plans and `destroy` plans are never approved by a policy: those checks run first.
- **`image_only` trusts the reviewed Terraform configuration.** The plan JSON lists the references in an expression, not the expression itself, so `aws_ecs_task_definition.app.arn != "" ? "<another arn>" : ""` and `replace(aws_ecs_task_definition.app.arn, …)` look the same as the bare `.arn`. A configuration change that rewires a service is caught by code review of the module or project, not by this check. A service with its own `for_each` or `count` never counts as image-only (its references include `each.key` or `count.index`), nor does one that indexes the task definition with a literal key; a service inside a module called with `for_each` or `count` is matched like any other. The fix, comparing a service's configuration with the last applied release's, needs history inputs (a later phase). *Decision for Kasper:* whether that limitation is acceptable for enforcing image-only approval on prod.
- A policy judges the plan Forest saw. It does not see image contents or runtime health, and a provider that hides an attribute change from the plan hides it from the policy too.
