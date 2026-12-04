---
type: Decision
title: Release steps survive server deploys, and move to runners
description: A forest process stops claiming before it is stopped and a deploy waits up to 20 minutes for the step it holds, through a platform-neutral lifecycle with an optional ECS adapter; release steps later move to separate runners with leases, fencing and retries.
resource: https://github.com/understory-io/forest/blob/main/apps/forest/crates/forest-server/src/release_drain.rs
tags: [releases, forest-server, runners, deployment, ecs, terraform]
status: draft
generated: { by: claude-code/claude-opus-5-5, at: 2026-12-03T23:30:00Z }
---

**A deploy, restart or loss of a forest-server replica should never kill a running plan or apply. Forest gets there in steps. The first: a replica stops claiming before it is stopped, and a deploy waits up to 20 minutes for the step it holds.**

## Context

On 3 December 2026 a forest-server prod deploy killed a running canopy-data-ui apply, and the failure cancelled the prod stage. The same had happened twice that week. Each replica runs Terraform in-process. ECS had marked the old task to stop, but it kept claiming releases for 86 seconds until SIGTERM arrived. After SIGTERM the 90-second drain sent SIGINT to an apply that needed longer. Fargate caps `stopTimeout` at 120 seconds, so the drain could not simply be raised.

## Decision

**Forest does not manage the platform.** forest-server, and later each runner, is a binary that some deployment starts and stops: ECS, Kubernetes, systemd. Forest never creates, scales or stops tasks. It keeps a drain contract and exposes signals; the platform acts on them.

- **Core contract.** A process claims work only while it accepts work. SIGTERM starts the drain: claiming stops, held steps get `FOREST_DRAIN_TIMEOUT_SECS` (default 1200 seconds), then Terraform gets SIGINT. A `Lifecycle` (crate `forest-lifecycle`) can add earlier signals:
  - `on_busy(true)` before every claim, and `on_busy(false)` once nothing is held. Core keeps the count and serialises the calls, so an idle signal never lands after a later claim's busy signal.
  - `is_stopping()`, checked after `on_busy(true)`, so a stop decided before the busy signal landed still refuses the claim.
  - An admission watch, `Accepting` or `Paused`. A pause can be lifted, and claiming resumes.
  - A stop budget. The drain after SIGTERM is cut to fit it, so SIGINT lands before the platform's SIGKILL.

  The default lifecycle does nothing, so SIGTERM alone is enough wherever the platform's grace period exceeds the drain (about 21 minutes with the default).
- **The deadline is 20 minutes per step.** A deploy waits at most that long for the step a replica holds. After that, killing it is acceptable.
- **ECS adapter** (crate `forest-ecs-task`, on only with `FOREST_LIFECYCLE=ecs`). It describes how Understory runs forest, not Forest's model.
  - Busy is ECS task scale-in protection. Every claim sets it with `ExpiresInMinutes=20`, so the 20 minutes count from the newest claim. There is no renewal timer. Protection is dropped when nothing is held. ECS deployments and scale-in skip protected tasks, which is how Fargate gets a 20-minute deadline despite its 120-second `stopTimeout`.
  - Claiming pauses when the task metadata says `DesiredStatus=STOPPED`, and while the task's deployment (`DescribeTasks` `startedBy`) is not the service's PRIMARY deployment and PRIMARY runs at least one task. A failed or rolled-back deployment lifts the pause.
  - On ECS a claim fails closed: if protection or the stop check fails, the release stays queued for another replica.
  - The stop budget is 120 seconds (`FOREST_ECS_STOP_BUDGET_SECS`, kept equal to the task's `stopTimeout`). The drain after SIGTERM is cut to leave 10 seconds of it unused, so it stays about 85 seconds.
  - Our deploy workflow (`.github/workflows/deploy-ecs.yml`) counts a deploy done once the only tasks left from older deployments are protected, with a 25-minute cap.

### Step 1b: the shutdown order is two notmad stages

forest-server's shutdown uses notmad 0.14's staged shutdown (`release_drain::staged_shutdown`) instead of wrapping components in `AfterDrain`. The order is unchanged:

1. **At SIGTERM**, claiming closes and these stop: the scheduler, the release and OAuth reapers, the intent coordinator, the integration event recorder and the secret rotator. A reaper running during the drain could fail a release that is still finishing.
2. **The release drain** is the next stage's pre-stop gate. Its window counts from SIGTERM: `FOREST_DRAIN_TIMEOUT_SECS` cut to the stop budget, then SIGINT and 15 seconds, then a 5-second handover.
3. **After the drain**, what releases use stops: gRPC, HTTP, checks, the Terraform state backend, the replica heartbeat (which marks the replica stopped only if every release stopped), the lifecycle driver and the ECS adapter, and the temp-directory cleanup.

notmad gives every stage the same force timeout, so it is the 5-second exit margin. A component that has not stopped by then is abandoned. For the first stage that is shorter than before (the whole budget): with nothing in flight, the process can now exit while a reaper or the rotator is mid-iteration, so their iterations must stay transactional. The drain itself bounds the gate, so the whole sequence stays within `shutdown_budget()` (about 110 seconds on Fargate). The server logs the order at startup as `shutdown order`.

Temp directories, which can hold plans and rendered secret variables, are removed in a tracked background task when dropped, instead of through `drop-queue`. The cleanup stage waits for those tasks, and `garbage_collect` still removes what a killed process leaves behind. The forest CLI still uses `drop-queue`, so it stays on notmad 0.11.

### What protection does not cover

Protection holds off deployments and scale-in only. It does not stop:

- `StopTask`;
- a failed container or load-balancer health check;
- Fargate task retirement;
- an out-of-memory kill or a lost host.

Those take the SIGTERM path, and on Fargate that drain is about 85 seconds. A step longer than 20 minutes is also stopped when its protection runs out during a deploy. Until interrupted steps are retryable (step 3 below), such a step fails the release, and a failed stage cancels the stages after it. **Until then, deploy forest-server to prod only when no long release is running.**

### Two versions run side by side

A superseded replica keeps running, on the old code, for as long as its step takes: it still serves gRPC and the Terraform state backend, and runs its reapers and sweepers. So **database migrations stay expand-only across one deploy**: the previous version must keep working against the new schema. Stopping a superseded replica's background loops is a possible follow-up.

## Steps

1. **forest-server deploys wait for in-flight steps** (this change): the lifecycle contract, the claim guard and gate, the ECS adapter, `TF_HTTP_RETRY_MAX=10` and `TF_HTTP_RETRY_WAIT_MAX=30` so a state call that hits a rolling replica is retried, the deploy wait, and task-role IAM in infrastructure-platform.
2. A `forest-release-job` mire aggregate per step attempt: claims by optimistic concurrency, a lease with a fence, guarded heartbeat, expiry and completion. Interrupted still means Failed.
3. Interrupted steps are retryable. A plan is re-planned. An apply is re-applied from its saved plan only if it never started; otherwise it is re-planned, and a changed plan goes back to approval. The state backend is fenced, and a dead fence's locks are released.
4. Separate `forest-runner` processes claim steps over gRPC, with no database access.
5. The runner ECS service in infrastructure-platform; embedded execution is then turned off in prod.
6. Metrics (oldest offered step, lease expiries, in-flight count) and alerts.

Scaling stays with the platform: Forest exposes metrics and never scales itself.

## Status

Draft. Step 1 is in review. Before it reaches prod it is verified on dev: a deploy during a long apply, and `--force-new-deployment` with the same task definition, both wait for the protected task.
