---
type: Decision
title: release show lists each destination once
description: forest release show prints one row per destination - the step that ran last by completion, start, assignment or queue time, the first of equal steps - and names its stage in the text, `--format json` and `--watch` output alike, as Forage's release page already chooses it; a failed deploy whose plan went stale stays FAILED, and marking it SUPERSEDED is left for a separate change.
resource: https://github.com/understory-io/forest/blob/main/apps/forest/crates/forest/src/cli/release/show.rs
tags: [decision, cli, releases]
status: draft
generated: { by: claude-code/claude-opus-5-5, at: 2026-12-09T14:00:00Z }
---

# Context

infrastructure-dash0's release comfortingly-worthy-groundhog planned `dash0` in `plan-prod` and failed to apply it in `deploy-prod`. `forest release show` printed `[prod] dash0 [SUCCEEDED]` and `[prod] dash0 [FAILED]` with no stage name, which read as one destination in two states. Forage's release page already keeps one row per destination: the most recent, by completion, start or assignment time, the first of equal steps.

The plan of that release is stale too: another release applied to `dash0` after it, and a newer release carries the replacement plan. Forest has no state for "failed, and since replaced": `SUPERSEDED` is only reachable from `QUEUED`.

# Decision

- `release show` keeps, per environment and destination, the step with the latest of `completed_at`, `started_at`, `assigned_at` and `queued_at` — the same choice Forage's release page makes, down to `assigned_at` standing in for a step that was handed out but never started and the first of equal steps winning — and names its stage: `✗ [prod] dash0 [FAILED] (deploy-prod)`. `--stage` filters the steps before that choice, which is how to read the plan row of a destination that has since been deployed.
- The choice covers every way `release show` prints destinations: the exact-intent and projected reads alike, including the snapshot `--watch` takes. `--format json` keeps its schema and each row's `stage_id`; the earlier `destinations[]` entries are gone with the rest of the collapse.
- A failed deploy stays `FAILED`. Moving a terminal release to `SUPERSEDED` touches the release state machine, the intent coordinator (which does not re-evaluate a finished intent), approvals, notifications and integration events that already reported the failure; it is proposed separately, not done here.

# Consequences

- Scripts that counted two rows for a planned and deployed destination now see one, in `--format json` as well; the stage list still has both stages, and `--stage <stage>` still selects one of them.
- A failed release whose plan was overtaken still reads `FAILED`; its failure and the stage that failed are what it shows.
