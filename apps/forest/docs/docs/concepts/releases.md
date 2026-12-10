# Releases

Releases are the core operation in Forest. They represent the act of deploying an artifact to one or more destinations, tracked as an event-sourced lifecycle.

## Release Lifecycle

Every release goes through a well-defined state machine:

```
Queued → Assigned → Running → Succeeded
                             → Failed
                             → TimedOut
                             → Cancelled
                             → Superseded
```

| State | Meaning |
|-------|---------|
| **Queued** | Waiting for a runner to pick it up |
| **Assigned** | A runner has claimed the work |
| **Running** | Deployment is in progress |
| **Succeeded** | Deployment completed successfully |
| **Failed** | Deployment failed |
| **TimedOut** | No progress within timeout (5 min assigned, 1 hr running) |
| **Cancelled** | Manually or automatically cancelled |
| **Superseded** | Replaced by a newer queued release under a `supersede_pending` policy |

A release can also stay **Queued** while a [soak-time policy](policies.md) for its environment is not yet met.

Forest enforces a **partial unique index**: only one release can be in-flight per project+destination at a time.

## The Three Steps

### 1. Annotate

An annotation creates an immutable record of what you're deploying and why:

```bash
forest release annotate \
  --annotation-only \
  --organisation my-org \
  --project-name my-service \
  --context-title "Deploy v1.2.3" \
  --commit-sha abc123 \
  --commit-branch main
```

The annotation captures three categories of metadata:

- **Source**: username, email, source type (manual, CI, webhook), run URL
- **Context**: title, description, web link, PR link
- **Reference**: commit SHA, branch, message, version, repository URL

An artifact belongs to the organisations whose projects annotated it, and only their members can read its spec and files. Once an artifact is annotated, a project in another organisation cannot annotate it: the server refuses with `artifact belongs to another organisation`. Releasing an artifact, or reporting its release failed, needs membership of every organisation that annotated it, and is refused with the same message otherwise; a trigger only releases the artifact under the same rule. Service accounts are exempt. An artifact nobody has annotated cannot be released: the server answers `artifact not found`.

!!! note
    This explicit-release recipe skips trigger evaluation with `--annotation-only`. For the normal pipeline-first flow, prepare then annotate without that flag, inspect the configured triggers and whole pipeline first, and do not also make the separate release call below.

### 2. Release

Execute the deployment:

```bash
forest release release <slug> \
  --organisation my-org \
  --project my-service \
  --environment prod
```

This creates one **release intent** with a release per destination. Each destination's release is an independent unit of work that a runner picks up and executes.

The slug printed by `annotate` names the artifact. `forest release release <slug> -e <env>` releases that same artifact again: this is how an artifact is promoted to another environment, or rolled back by releasing an earlier slug. There is no separate rollback command.

### 3. Follow

Stream progress in real-time:

```bash
forest release show <slug> --follow
```

The wait stream includes:

- Log lines from the runner
- Status transitions
- Pipeline stage updates (if using a pipeline)

### Release pipeline diagram

In the fork's Forage UI, an individual release's **Release pipeline** workspace
sits below a compact context header. Default project **Releases** and the
all-project overview remain timeline-first, with no large graph or graph fetch.
Open the project's **Graph** tab beside Releases for its optional **Environment
status** workspace. Environment lanes wrap after four destination cards; shared
connectors keep the lanes separate. Each physical destination has one card with
current and incoming context. On this tab, expanding an active entry lazily
loads its full pipeline. Original timelines and stage disclosures remain;
there is no lower-resolution replacement.

The server lays out dependency columns, with separate nodes for each stage's
destination runs, plan approvals and current policy evaluations. Plan and
deploy executions remain separate; a newer release's destination status does
not rewrite an older execution. Text labels distinguish running, next, queued,
waiting, blocked, failed and terminal states.

Within a pipeline, completed, active and future nodes all remain visible.

The pipeline camera automatically focuses current work; **Fit** shows the entire
graph. Desktop environment workspaces start with **Fit**; **Active** frames an
active environment and its destinations. Drag or middle-drag to pan, scroll to
zoom, or expand to fullscreen. Cards include environment, execution progress,
duration and waiting/failure context. Select a node to pin its inspector.
Pipeline details also show available plan previews.

An expanded Graph-tab pipeline fetches output only when its inspector's **Plan**
tab opens; the environment workspace has no plan/log controls. Collapsed and initially
inactive entries make no pipeline graph request.
Detail approval controls submit the existing CSRF-protected forms; overview
controls link to the release. Keyboard users can Tab to nodes, press Enter to
select, and use F/A for Fit/Active.
Details poll every ten seconds while unfinished, visible and on-screen. Overview
refreshes coalesce at most once per ten seconds while visible; only expanded
visible pipelines fetch their graph. Both preserve manual views and pinned
inspection. Running emphasis respects reduced motion.

Each Graph-tab destination card keeps current completed operations alongside
incoming changes, with a pending count when several are queued. Its inspector
retains each operation's provenance, state, reason and timing. A newer completion
does not hide queued work, and pinned selection follows the physical target
across operation changes. Plan completion is not deployment success; missing
operation provenance is labelled. Configured destinations without current state
are unknown, not deployed.

The shared renderer and real Plan output were browser-verified on dev and
production at revision `a2e01b20`. The subsequent opt-in navigation and compact
header revision has separate checks recorded in Forage spec 018.

## Combined Command

`forest release create` prepares and annotates, auto-detecting organisation, project and git context:

The no-target form below is in **v0.3.17** and newer. Released v0.3.16 requires an environment and skips triggers; use `prepare` + `annotate --source-type ci` for a version-independent trigger flow. A build from source may print an older number, so check `create --help`.

```bash
forest release create --source-type ci       # triggers decide; usually the project's pipeline
forest release create --environment dev      # release to dev directly, triggers skipped
```

Without `--environment` or `--destination`, matching triggers release the annotation, and they may deploy through the whole pipeline, including prod. With a target, it releases there directly **unless `--skip-commit` or `--pipeline` is supplied**. `--skip-commit` enables triggers even with `-e dev`; `--pipeline` runs the whole pipeline, not just dev. Neither is an environment fence.

## Force Release

If a release is already queued for a destination, use `--force` to cancel it and jump to the front. `--force` does not bypass [policies](policies.md):

```bash
forest release release --environment prod --force
```

## Release with Pipeline

Use `--pipeline` to route the release through the project's configured [pipeline](pipelines.md). The whole pipeline runs, whatever `--environment` says:

```bash
forest release release <slug> --environment dev --pipeline
```

## Event Sourcing

Releases are stored as an append-only event log (`release_events` table) with a materialized projection (`release_states` table). This provides:

- Full audit trail of every state transition
- Consistent state even under concurrent access
- NATS-based real-time notifications

## Deployment Events

Since v0.3.20, a Terraform deploy classifies the plan it is about to apply. The release log shows `forest: this apply is classified as <none|infrastructure|rollout> (<n> changed resources)`. A deploy without a plan stage runs `plan -out` and applies that plan instead of `apply -auto-approve`. A `rollout` writes an integration event when the release finishes. See [Integration Events](integration-events.md).

After v0.3.21, a Terraform plan stage also records a redacted copy of its plan for release policies and logs `forest: policy input recorded (<n> changed resources, image-only: <true|false>)`. The copy holds resource addresses, actions and the names of changed attributes, not their values, apart from a few image references; anything Terraform marks sensitive stays out. Destroy plans are not recorded, and reading the plan is given 120 s; when it is not recorded the log says `forest: no policy input for this plan: <reason>` and a policy will ask for a human. Nothing acts on it yet.

## Release Reaper

A background process monitors stuck releases:

- **Assigned** or **running** releases whose runner has sent no heartbeat for 90 seconds fail with "release heartbeat lost". Up to forest-server v0.3.18, a server restart mid-deploy ended in-process releases this way; later servers drain first (see [Server restarts](#server-restarts)).
- **Assigned** releases that haven't started within 5 minutes are timed out
- **Running** releases that haven't completed within 1 hour are timed out

Every release that starts sends a `RELEASE_STARTED` notification, whether `forest release` or a matching trigger began it (triggered releases since forest-server after v0.3.18; earlier servers sent it for manual releases only).

This prevents releases from being permanently stuck if a runner crashes. A reaped release sends a `RELEASE_FAILED` notification like any other failure, so Slack messages and webhooks show it as failed (since forest-server after v0.3.18; earlier servers sent none).

## Server restarts

forest-server is a binary that some deployment starts and stops: an ECS service, Kubernetes, systemd. Forest never creates, scales or stops its own replicas. What it promises is a drain contract.

Since forest-server after v0.3.18, a server that receives SIGTERM drains instead of dropping the releases it is running:

1. It stops claiming queued releases at once, so another replica picks them up, and its health check reports `accepting-releases` as unhealthy.
2. Releases already running inside the server get the drain timeout to finish and are recorded as usual. The timeout is `FOREST_DRAIN_TIMEOUT_SECS` (flag `--drain-timeout-secs`): 1200 seconds (20 minutes) by default after v0.3.21, and 90 seconds in v0.3.21 and earlier.
3. A release still running after that is interrupted: Terraform gets SIGINT and up to 15 seconds to stop cleanly, save its state and release its state lock.
4. Whatever is left then fails immediately with "interrupted by forest-server shutdown" and a `RELEASE_FAILED` notification, rather than 90 seconds later as "release heartbeat lost". The next queued release for that destination starts on another replica.

The server exits within the drain timeout plus 25 seconds, so the platform's stop grace period must be at least that: `terminationGracePeriodSeconds` on Kubernetes, `TimeoutStopSec` on systemd, `stopTimeout` on ECS on EC2. With the default, give it about 21 minutes, and a deploy waits up to 20 minutes for a running step.

### Lifecycle adapters

Some platforms cannot wait that long. After v0.3.21, `FOREST_LIFECYCLE` (flag `--lifecycle`) selects an adapter that hears from the platform earlier. The default, `none`, relies on SIGTERM alone.

`ecs` is for ECS on Fargate, which sends SIGKILL at most 120 seconds after SIGTERM:

- **Protection while busy.** Every release the server claims sets ECS task scale-in protection for 20 minutes from that claim, and protection is turned off once the server holds nothing. ECS deployments and scale-in skip protected tasks, so a deploy waits up to 20 minutes for the newest step instead of stopping the task under it. Protection is not renewed: after 20 minutes ECS may stop the task, and the SIGTERM steps above apply.
- **Stopping claims early.** The server stops claiming once ECS marks its task to stop, which comes before SIGTERM. It also pauses while a newer deployment of its service is running a task, and claims again if that deployment fails or is rolled back. A paused server keeps serving everything else, including the Terraform state backend its running releases use.
- **A claim it cannot protect is refused**, and the release stays queued for another replica. The task role needs `ecs:UpdateTaskProtection` and `ecs:DescribeTasks` on the cluster's tasks, and `ecs:DescribeServices` on the service.
- **The drain after SIGTERM is cut to fit** `FOREST_ECS_STOP_BUDGET_SECS` (default 120; set it to the task's `stopTimeout`): about 85 seconds, so Terraform still gets SIGINT before ECS sends SIGKILL.

Protection does not hold off `StopTask`, a failed health check, Fargate task retirement, a lost host or an out-of-memory kill. Those take the SIGTERM path, and on ECS that drain is the short one.

Without `FOREST_RELEASE_JOBS=on`, interrupted releases are failed, not re-queued (with it, see [Interrupted steps are retried](#interrupted-steps-are-retried)): a half-applied Terraform run, a saved plan that no longer matches state, or a provider call already in flight is not safe to start again without someone looking at it. Re-run the release once you have checked the destination. If Terraform had to be killed rather than stopping on SIGINT, its state lock stayed held on forest-server v0.3.18 and earlier and needed `forest state unlock`; after v0.3.18 the replica releases the lock itself once Terraform has exited or been killed, and a lock left by a replica that disappeared is cleared by the next release once that replica has marked itself stopped or been silent for `FOREST_REPLICA_GONE_SECS` (default 20 minutes) (see [State locks](destinations.md#state-locks)). The reaper never removes locks.

Remote runners are not failed when the server they are connected to shuts down: the server closes their stream after the drain and they reconnect to another replica. A runner reconnects only after the release it is running ends, so a remote release that outlives the drain by more than the 90-second heartbeat window is still reaped.

Why it works this way, and what comes next, is recorded in the `release-runners` decision in the repository's knowledge bundle (`docs/decisions/release-runners.md`).

## Who owns a running release

After forest-server v0.3.21, a server started with `FOREST_RELEASE_JOBS=on` (flag `--release-jobs on`; default `off`) runs each in-process plan or apply as a **job** with an owner and a lease, instead of only marking the release running. Nothing changes in how you start or follow a release, and a failure still fails the release as before. What changes is who may finish it and when another replica may give up on it.

- **One owner, recorded.** The replica that starts a release claims its job, `embedded:<replica>`, in the same transaction that moves the release to running. The job's history records who held it and when.
- **A lease, renewed every 10 seconds.** The owner holds the release for 60 seconds at a time. A replica that has not managed to renew for 30 seconds stops its own Terraform (SIGINT, then a kill after 15 seconds) and reports nothing more. That covers a replica cut off from the database as well as one that is frozen.
- **Expiry interrupts the job.** When a lease has been over for 30 seconds more, any replica marks the job interrupted and removes the Terraform state lock that job held. The owner has stopped by then, so nothing can still be applying. The release goes back to the queue for its next attempt (see [Interrupted steps are retried](#interrupted-steps-are-retried)). The release reaper's 90-second heartbeat and one-hour timeouts do not apply to these releases.
- **A fenced owner cannot write.** Each claim carries a fence number, and the Terraform state backend accepts a state write, lock or unlock only from the current fence (an old one gets HTTP 409, or 423 for a lock). The saved plan and plan output are fenced the same way.
- **A job is offered, claimed, then ends** `succeeded`, `failed`, `interrupted` or, after v0.3.21, `withdrawn`. A job is claimed only in the same transaction that moves its release from queued to assigned, so a release that has left the queue never has its job claimed. A job still offered when its release left the queue another way (cancelled, superseded, refused, or run by a server without jobs) is withdrawn by the next lease-watchdog pass, within about 10 seconds; each replica logs how many such jobs are waiting to be withdrawn when it starts, and one line per job it withdraws.
- **A run cap instead of the one-hour timeout.** The owner interrupts and fails its own release after `FOREST_RELEASE_JOB_RUN_CAP_MINUTES` (default 180, at most 330): "the release ran longer than the run cap". A live lease proves the server is alive, not that Terraform is making progress.

Releases run by remote runners are not jobs yet, and keep the reaper's rules.

Things to know when operating it:

- **Losing the database stops every job.** Every owner stops its Terraform once it has failed to renew for 30 seconds, even though no replica can expire anything while the database is down. A database failover that takes longer than that fails every running release.
- **An owner that loses its lease after Terraform finished still reports nothing.** The retry re-plans, finds nothing left to apply and succeeds.
- **Rolling back to a server without jobs.** Older servers accept a job's state credential, but read its lock as an operator's: they never clear it, so a lock a dead job left needs `forest state unlock`. They also apply the reaper's one-hour timeout to releases that are still running as jobs. Going back from a server after v0.3.21 that withdraws jobs to one before it: delete that migration's row first (`DELETE FROM _sqlx_migrations WHERE version = 20261206120000`), or the older server refuses to start (sqlx `VersionMissing`). The wider job state check can stay; older servers ignore `withdrawn` jobs.

## Interrupted steps are retried

After forest-server v0.3.21, with `FOREST_RELEASE_JOBS=on`, a release step that is interrupted rather than failed is retried, so a server deploy or a lost replica no longer fails the release and cancels the stages after it. A step is interrupted when:

- its lease expired, because its replica stopped, was lost or was cut off from the database;
- its replica shut down and the step outlived the drain window.

A step that fails on its own (Terraform reports an error, the run cap is reached, a policy refuses it) still fails the release, whatever its message says.

In the same transaction that records the interruption, Forest removes the interrupted attempt's Terraform state lock and puts the release back in the queue with its next attempt. Another replica then takes it, and what that attempt does depends on how far the last one got:

| Interrupted step | Next attempt |
|---|---|
| A plan | Plans again. Plans change nothing. |
| An apply that had not started applying | Runs the step again. A deploy with an approved plan applies the same saved plan, which nothing has touched. |
| An apply that had started applying | Plans again without applying. An empty plan means the change landed: the step succeeds. A plan with changes fails the release with "apply was interrupted after it started; the re-plan has N changes left; review it and release again", and the deploy log shows that plan. The saved plan from the plan stage is deleted when the apply is interrupted, so nothing can apply it a second time. |

Forest knows an apply started because it records that, and commits it, before Terraform starts applying. It records that once per step, so a destination with several Terraform roots counts as started as soon as the first root applies; the retry then re-plans every root, and roots that never applied show their changes and fail the release for review.

**Limits.** A release step gets at most 3 attempts in all, and at most 1 more after any attempt that had started applying. Past that the release fails with "interrupted N times; last: <why>", and the stages after it are cancelled as before. Until then the release only shows as queued or running again. Three server deploys during one long apply use up all three attempts.

**A retry was admitted already.** It skips the soak time, `supersede_pending` and the plan guard, and newer releases for the same destination wait for it. A policy that refuses the release, such as a branch restriction added meanwhile, still fails it. A retry that stays queued, for example because no replica runs releases in-process, holds the destination until it runs; cancelling it frees the destination.

**Following a retry.** `forest release show` prints the step's attempt and one line per interruption under the destination, for example:

```text
  ▶ [prod] infra [RUNNING]
    attempt 2
    ↻ attempt 1 interrupted: apply step: its forest-server replica stopped renewing its lease (terraform exit: unknown); attempt 2 re-plans to check what the interrupted apply left
```

`terraform exit` says whether Terraform stopped on SIGINT (`graceful`), was killed (`killed`), or nobody saw it end (`unknown`, after a lost lease).

**Turning retries off or rolling back.** A server without retries (an older version, or this one with `FOREST_RELEASE_JOBS` off) runs a queued retry as a new run, without these rules. Where the interrupted attempt had started applying, the saved plan is already gone, so a gated deploy fails with "Refusing to re-plan and apply something nobody approved — re-run the release" and needs a manual re-run; a deploy without a plan stage plans and applies afresh, as a manual re-run would. No saved plan is applied twice. To see which queued releases that will affect:

```sql
SELECT rs.release_id, j.attempt
FROM release_jobs j JOIN release_states rs ON rs.release_id = j.release_state_id
WHERE j.state = 'offered' AND j.attempt > 1 AND rs.status = 'QUEUED'
  AND EXISTS (
      SELECT 1 FROM release_jobs prior
      WHERE prior.release_state_id = j.release_state_id
        AND prior.attempt < j.attempt
        AND prior.apply_started_at IS NOT NULL
  );
```
