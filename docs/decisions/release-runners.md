---
type: Decision
title: Release steps survive server deploys, and move to runners
description: A forest process stops claiming before it is stopped and a deploy waits up to 20 minutes for the step it holds, through a platform-neutral lifecycle with an optional ECS adapter; release steps later move to separate runners with leases, fencing and retries.
resource: https://github.com/understory-io/forest/blob/main/apps/forest/crates/forest-server/src/release_drain.rs
tags: [releases, forest-server, runners, deployment, ecs, terraform]
status: draft
generated: { by: claude-code/claude-opus-5-5, at: 2026-12-05T21:30:00Z }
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

forest-server's shutdown uses notmad's staged shutdown with 0.15's per-stage limits (`release_drain::staged_shutdown`) instead of wrapping components in `AfterDrain`. The order is unchanged:

1. **At SIGTERM**, claiming closes and these stop: the scheduler, the release and OAuth reapers, the intent coordinator, the integration event recorder and the secret rotator. A reaper running during the drain could fail a release that is still finishing.
2. **The release drain** is the next stage's pre-stop gate. Its window counts from SIGTERM: `FOREST_DRAIN_TIMEOUT_SECS` cut to the stop budget, then SIGINT and 15 seconds, then a 5-second handover.
3. **After the drain**, what releases use stops: gRPC, HTTP, checks, the Terraform state backend, the replica heartbeat (which marks the replica stopped only if every release stopped), the lifecycle driver and the ECS adapter, and the temp-directory cleanup.

Each stage has its own grace, after which what has not stopped is aborted at its next `.await` (notmad 0.15 aborts; 0.14 detached it and let it run on). The first stage gets `at_sigterm_grace()`: the drain window cut to between 5 and 30 seconds. It runs inside the drain window, which counts from SIGTERM, so it costs nothing (with a window under 5 seconds it can overrun it by the difference), and a reaper, the recorder or the rotator caught mid-iteration at SIGTERM usually finishes it. One that does not is dropped mid-iteration. Each of their writes is a single statement or one transaction, and the next run picks up what was not written, so a drop leaves nothing half-written. What a drop can lose is what follows a committed write: the release reaper's NATS status wake (consumers also poll) and its Slack/webhook notice for a release it failed just before the drop. The stage after the drain keeps the 5-second exit margin. The drain bounds its own gate, so the whole sequence stays within `shutdown_budget()` (about 110 seconds on Fargate). notmad's `shutdown_deadline` sits 5 seconds above it (115 seconds on Fargate) as the backstop for a `close()` that hangs. The server logs the order at startup as `shutdown order`.

Temp directories, which can hold plans and rendered secret variables, are removed in a tracked background task when dropped, instead of through `drop-queue`. The cleanup stage waits for those tasks, and `garbage_collect` still removes what a killed process leaves behind. The forest CLI still uses `drop-queue`, so it stays on notmad 0.11.

### What protection does not cover

Protection holds off deployments and scale-in only. It does not stop:

- `StopTask`;
- a failed container or load-balancer health check;
- Fargate task retirement;
- an out-of-memory kill or a lost host.

Those take the SIGTERM path, and on Fargate that drain is about 85 seconds. A step longer than 20 minutes is also stopped when its protection runs out during a deploy. Until interrupted steps are retryable (step 3 below, on prod), such a step fails the release, and a failed stage cancels the stages after it. **Until then, deploy forest-server to prod only when no long release is running.**

### Two versions run side by side

A superseded replica keeps running, on the old code, for as long as its step takes: it still serves gRPC and the Terraform state backend, and runs its reapers and sweepers. So **database migrations stay expand-only across one deploy**: the previous version must keep working against the new schema. Stopping a superseded replica's background loops is a possible follow-up.

### Step 2: a release step is a leased, fenced job

Behind `FOREST_RELEASE_JOBS=on` (default off), each in-process plan or apply is a `forest-release-job` stream, `{release_id}/{attempt}`, projected to `release_jobs`. Interrupted still means Failed.

- **Claim, complete and expire are each one transaction**, which also records the release's transition (`emit_event_in`). NATS is told after commit. Lock order everywhere: `release_jobs` → `release_states` → `terraform_state_locks`.
- **The lease** is `leased_until` plus a `fence` (the claim's stream version) on the projection, renewed every 10 seconds without an event. The holder stops its own Terraform once no renewal it sent has succeeded for 30 seconds, and reports nothing. Any replica expires a lease 30 seconds after it ran out, by database time, and fails the release. The holder is dead about 40 seconds before that.
- **Fencing reaches Terraform.** The state credential's principal is `job:<id>@<fence>`. State write, lock and unlock, the saved plan, the plan output and the `ApplyStarted` marker each check the fence with a share lock on the job row inside their own transaction. A job's locks are removed only by compare-and-delete on that principal.
- **Attempts survive a rollback from step 3.** A claim takes the release's open offered attempt, or else the one after its highest, or else attempt 1. So this code also claims a retry that a step-3 server queued, as a fresh attempt through normal admission. The reaper skips a release only while a job holds it (`claimed`). An offered job left behind by a run without jobs does not hide that run from the reaper. This code does not apply step 3's retry rules. Step 3 discards the saved plan once `ApplyStarted` is recorded, so when this code claims such a retry, a stage that was planned and approved finds no saved plan. It fails safely with "Refusing to re-plan and apply something nobody approved — re-run the release". A deploy without a plan stage re-plans, as a re-run does.
- **Run cap.** A live lease shows the process is alive, not that Terraform is progressing, so the holder interrupts and fails its own step after `FOREST_RELEASE_JOB_RUN_CAP_MINUTES` (default 180). The reaper skips job-backed releases, decided in its SQL.
- **Rollback.** The migration only adds a table. `release_states` keeps `runner_id = in-process` and its heartbeat columns. Older servers accept a `job:` credential, because the principal is opaque to verification, but they read its lock as an operator's and never clear it, and their reaper still times out a job-backed step after an hour. Turning the flag off is the first rollback; the lease watchdog runs either way.
- **Accepted cost.** If the database is unreachable for more than 30 seconds, every holder stops its Terraform.

### Step 3a: an interrupted step is requeued and retried

With `FOREST_RELEASE_JOBS=on`, a job that ends `Interrupted` no longer fails its release. A job is interrupted when its lease expires (the holder stopped, was lost or fenced itself) or when its holder's drain ran out (`Interrupted { reason: drained }`, reported through the fence like a completion).

- **One transaction.** Lock order `release_jobs` → target advisory lock → `release_states` → `terraform_state_locks` → `terraform_plans`: the job's `Interrupted` event, then `release.requeued` (ASSIGNED/RUNNING → QUEUED, clearing runner and start times), then the compare-and-delete of the dead fence's locks (and, if it had started applying, its saved plan), then `Offered` for `{release_id}/{attempt+1}`. A user cancel that commits first wins: the transition is refused, only the job ends, and its locks still go. Attempt n+1 never meets its predecessor's lock.
- **Typed, not textual.** The drain's interrupt and abandon produce a `release_drain::Interrupted` error carrying how terraform ended (`graceful` after SIGINT, `killed` after abandon, `unknown` after a lost lease). It is recorded on the `Interrupted` event as `tofu_exit`. A provider error whose message says "interrupted" stays a failure. The run cap stays a failure.
- **Retry rules** are a pure function of the interrupted attempt: a plan plans again; an apply without `ApplyStarted` runs again, so a saved plan is applied as it was; an apply with `ApplyStarted` only re-plans (`DestinationEdge::remaining_changes`). An empty re-plan is Succeeded ("converged on retry"). A non-empty one is Failed with "apply was interrupted after it started; the re-plan has N changes left; review it and release again", for ungated deploys too, whatever `tofu_exit` says. Parking that case in approval is step 3b.
- **One counter per release_state.** At most 3 attempts of any kind, and at most 1 more after an attempt that recorded `ApplyStarted`. Past that: Failed, "interrupted N times; last: <why>", and the stage fails as before. Three forest-server deploys during one long apply use all three.
- **Saved plans (step 2 review N1, N8).** `TerraformPlanStore::discard` checks the fence; a holder whose lease ran out cannot discard, even before the watchdog expires it. An apply interrupted before `ApplyStarted` keeps its saved plan, and the retry applies it. Once `ApplyStarted` is recorded (committed, fenced, before terraform apply spawns), the interruption's transaction deletes the (intent, destination)'s saved plan after the lock compare-delete: the hazard is a plan outliving an apply that started, and a hard kill never returns to `release()` to discard it. Step 3a's own retry only re-plans and never reads it. A release that ends failed (give-up at the cap, the run cap, or any failed completion) drops its saved plan in the same transaction, since nothing applies it any more. A lease lost after a successful apply is therefore retried, re-plans to empty and succeeds. Plans stay keyed by intent and destination: only that intent's plan stage writes the key, so a retry cannot pick up another release's plan.
- **Admission.** A retry was admitted already, so it skips `supersede_pending`, the soak time and the plan guard; a policy deny still fails it. `supersede_pending` never retires a queued retry, and newer releases for the destination wait while one is queued: the sweep, the scheduler and the claim check it, and requeue and claim take a transaction-scoped advisory lock on the target (project and destination), so a newer release cannot slip in between a requeue and the check. Two retries for one target (a plan and a deploy) do not hold each other. A retry that is never claimed holds its target until someone cancels it.
- **One claim path.** Step 2's attempt-aware claim takes the offered retry, so first attempts and retries are claimed the same way; step 3a adds the target lock and the hold check to it.
- **Visibility.** `ReleaseStepState` gains `attempt` and `interruptions` (the requeue reasons, read from `release.requeued` only). `forest release show` prints them under the destination.
- **Rollback.** Nothing older reads `release_events.event_type`; webhooks and event sinks read the `org_events` status, which is `QUEUED`. Step 2 claims a queued retry as a fresh attempt through normal admission (see its attempt bullet), so a rollback with the flag on leaves nothing stuck. What step 2 does not do is step 3's retry rules, and neither does the path without jobs (the flag off), because the verify step sits only on the job path. That is safe by construction: an attempt interrupted after `ApplyStarted` has already lost its saved plan, so a gated deploy refuses ("Refusing to re-plan and apply something nobody approved — re-run the release") and an ungated one plans afresh, as a manual re-run does. Nothing applies a stale plan twice. `SELECT rs.release_id, j.attempt FROM release_jobs j JOIN release_states rs ON rs.release_id = j.release_state_id WHERE j.state = 'offered' AND j.attempt > 1 AND rs.status = 'QUEUED' AND EXISTS (SELECT 1 FROM release_jobs prior WHERE prior.release_state_id = j.release_state_id AND prior.attempt < j.attempt AND prior.apply_started_at IS NOT NULL)` lists the releases that will fail that way and need a manual re-run; it is informational, not a gate. Left-behind offered jobs (a requeued release later cancelled, refused or run without jobs) are inert: every reader keys on a `QUEUED` release or a `claimed` job. Step 4a withdraws them.

### Step 4a: offered jobs whose release left the queue are withdrawn

Before runners poll for work (step 4), an offered job must never outlive its release's place in the queue. Two rules make that hold.

- **A claim commits only together with its release's QUEUED → ASSIGNED**, whatever path claims it. The claim writes `Claimed` and moves the release through `emit_event_in` in one transaction. A release that is not `QUEUED` refuses that transition, and the refusal rolls the claim back, so a left-behind offered job is never claimed and nothing is written. This is the safety rule; a test seeds an offered job on a FAILED, SUCCEEDED and CANCELLED release and claims nothing.
- **The watchdog withdraws them, as cleanup.** Each tick (10 seconds), every replica ends offered jobs whose release is not `QUEUED` with a `Withdrawn { release_status }` event, projected as `withdrawn`, through the aggregate with optimistic concurrency. A conflict (a claim, or another replica's sweep) skips the job until the next tick. The sweep reads `release_states` without `FOR UPDATE`: a release that is not `QUEUED` returns to the queue only through a requeue, which offers a new attempt in its own transaction, so the job read stays unclaimable. On start each replica logs how many offered jobs are waiting to be withdrawn (an upper bound: every replica counts the same backlog, and a sweep takes at most 100), then one INFO line per job it withdraws. The sweep relies on one invariant, stated in the module docs: outside a transaction, an offered job exists only on a `QUEUED` release.
- **What it covers.** Every way a release leaves the queue without the job: a cancel, a supersede, a refusal, the force release's raw cancel, and a run by a server without jobs that ends through the runner webhook (how gate 6's three dev rows arose). None of those paths withdraws anything itself, so the lock order of steps 2 and 3a is unchanged, and the generic release event store still writes no job aggregates. A stale job lives at most one tick. Anything that reports offered work (the oldest-offered metric of step 6) must still join a `QUEUED` release.
- **Anything that offers a job keeps that invariant.** `Release`, not wired yet, moves a claimed job back to offered: whatever starts calling it must requeue the release in the same transaction. The same holds for step 3b's parking in approval and step 4c's pool mode.
- **Rollback.** The migration only widens the `release_jobs` state check with `withdrawn`. Older code never writes it, and every query it runs keys on `offered` or `claimed`, so it never reads a withdrawn row; it never loads a withdrawn stream either, because that release has left the queue. A reverted image refuses to start on a migration it does not know (sqlx `VersionMissing`, as with step 2): delete the step-4a row from `_sqlx_migrations` first (`DELETE FROM _sqlx_migrations WHERE version = 20261206120000`). The wider check can stay.

## Steps

1. **forest-server deploys wait for in-flight steps** (this change): the lifecycle contract, the claim guard and gate, the ECS adapter, `TF_HTTP_RETRY_MAX=10` and `TF_HTTP_RETRY_WAIT_MAX=30` so a state call that hits a rolling replica is retried, the deploy wait, and task-role IAM in infrastructure-platform.
2. **Release steps are leased, fenced jobs** (behind `FOREST_RELEASE_JOBS`; see above): the `forest-release-job` aggregate, the guarded heartbeat, expiry and completion, the fenced state backend, and lock release on expiry. Interrupted still means Failed.
3. Interrupted steps are retryable (behind `FOREST_RELEASE_JOBS`). **3a** (see above): requeue in the interruption's transaction; a plan is re-planned; an apply is re-applied from its saved plan only if it never started (`ApplyStarted`); otherwise it is re-planned, and an empty plan succeeds while a changed one fails for review. **3b**: a changed re-plan parks the deploy stage in approval instead, with its own plan and gate. `FOREST_RELEASE_JOBS` is removed once jobs have soaked.
4. Separate `forest-runner` processes claim steps over gRPC, with no database access. **4a** (see above): offered jobs whose release left the queue are withdrawn, and a claim commits only with its release's QUEUED → ASSIGNED.
5. The runner ECS service in infrastructure-platform; embedded execution is then turned off in prod.
6. Metrics (oldest offered step, lease expiries, in-flight count) and alerts.

Scaling stays with the platform: Forest exposes metrics and never scales itself.

## Status

Draft. Steps 1, 2, 3a and 4a are in review. Step 4a's dev gate: the first sweep after deploy withdraws gate 6's three left-behind rows, and no offered job is left on a release that is not `QUEUED`. Step 3a rolls out on dev with the flag on: a replica stopped mid-apply (`kill -STOP`, then a requeue on another replica), a stop mid-plan, a forced kill after `ApplyStarted`, a two-stage dev → prod pipeline whose dev apply is interrupted once (prod stays pending, dev succeeds, prod proceeds), and rollback rehearsals with a retry in flight: the flag turned off, and the code taken back to step 2 with the flag on (step 2 claims it as attempt 2 and finishes it, or, after a started apply, refuses for lack of a saved plan). Step 2 rolls out on dev with the flag on first: a deploy during a 10-minute apply, a replica stopped mid-apply, and a rollback during a job-backed apply. Before it reaches prod it is verified on dev: a deploy during a long apply, and `--force-new-deployment` with the same task definition, both wait for the protected task.
