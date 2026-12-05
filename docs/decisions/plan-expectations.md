---
type: Decision
title: A plan stage can declare what its plan must do, and approval is refused when it disagrees
description: Proposed. A plan stage may carry expectations (exact import set, maximum destroys, resource types that must not be created); forest checks the reduced plan against them when it is saved, shows the result, and refuses approval on a mismatch. Deny-only, so it can be enforced without the trust questions of an approving policy.
resource: https://github.com/understory-io/forest/blob/main/apps/forest/crates/forest-policy/src/plan.rs
tags: [plans, approvals, policies, adoption]
status: draft
generated: { by: claude-code/claude-opus-5-5, at: 2026-12-04T16:26:38Z }
---

**Proposed: a plan stage may declare expectations about its plan. Forest checks them against the reduced plan once the plan is saved, prints the result in `release show`, and refuses `release approve` when any of them fails.** It is a refusal only. It never approves anything, so unlike an approving [policy](/decisions/policy-decisions.md) it can be enforced from day one.

## Context

Moving crowdin-sync onto Forest (December 2026), each adopting plan had about 30 resources. The safety gate was a human reading it for three facts: it imports exactly the expected addresses, it destroys nothing, and it creates no event source mapping, route, integration or queue (a create there means a duplicate of something adopted). A misread could duplicate a mapping or delete a shared route. Every future Lambda migration repeats this reading, twice per function.

Policies (shadow mode) already see the reduced plan, but they cannot enforce yet, and the reduced plan does not carry imports: an import-only change is a no-op action, and `Plan` keeps actions, not `importing`.

## Proposal

- **Declaration.** `expect` on a `plan` stage (pipelines and presets), or per release with `forest release prepare --expect <file>`, which is recorded on the annotation and wins over the stage. Fields:
  - `imports`: the exact set of addresses the plan must import. Any extra or missing address fails.
  - `max_destroy`: the number of deletes allowed, not counting replaces. Default unset.
  - `no_create_types`: resource types that must not be created, such as `aws_lambda_event_source_mapping` or `aws_apigatewayv2_route`.
- **Reduction.** `PlanChange` gains `importing: bool`, and an import-only change is kept rather than dropped as a no-op. The reduction stays value-free.
- **Check.** It runs where the reduced plan is recorded (`record_policy_plan`), per destination, over the merged roots. It is saved next to the plan as `expectations: met | failed(<reasons>)`. A missing reduced plan counts as failed. Destroy plans record no reduced plan today, so a destroy stage with expectations would always fail until that changes. Expectations are for deploy plans first.
- **Effect.** `approve_plan_stage` refuses a stage whose saved plan failed, with the reasons, the same way it refuses a stale plan. `auto_approve` never approves a failed one. An org admin can override, and the override is audited. That is the override [policy decisions](/decisions/policy-decisions.md) proposes for a policy deny, also not built yet. If this ships first, it builds that override.
- **Shown.** `release show` prints `expectations: met`, or one line per failure (for example `imports: missing aws_lambda_permission.api`), under the plan stage.

## Size and order

Too big for one small PR: proto (stage config and annotation), pipeline and preset validation, the reduction change, the check and its record, the approve refusal, the CLI (`prepare --expect`, `release show`), the Terraform provider and Forage stubs. Suggested slices:
1. Reduction carries `importing`, with fixtures.
2. Stage `expect`, recorded and shown, not enforced.
3. Refusal on approve.
4. `prepare --expect`.

Until then, a script in forest-modules can check an adopting plan's JSON for the same three facts. That was change 7 of the crowdin-sync migration review. Timing touches the approval path, so agree it with the release-runners work.

## Open questions for Kasper

- Stage-level, release-level or both? A release-level file suits a one-off adoption. A stage-level setting suits standing rules such as "prod never destroys".
- Whether expectations should become a policy helper (`expect(...)` in Rhai) once policies enforce, instead of a separate mechanism.
