---
type: Decision
title: Forest prod auto-promotes
description: Healthy dev and idle prod allow automatic promotion of the same Forest image digest, with an opt-in stop and rollback on unhealthy prod.
resource: https://github.com/understory-io/forest/blob/main/.github/workflows/deploy-ecs.yml
tags: [ci, deploys, ecs]
status: stable
generated: { by: openai-codex/gpt-6.3-astra, at: 2026-12-15T20:31:13Z }
---

# Forest prod auto-promotes

The main CI pipeline promotes the Forest image digest that passed dev. Under the Forest dev deploy lock, CI checks that the candidate task definition is running healthy on all required tasks, that the actual Forest container digest matches, and that the registry answers three consecutive readiness requests. A missing candidate proof blocks only Forest prod; Forage keeps the existing shared dev gate. The CLI's tagged release workflow does not trigger this deploy.

The prod job holds the existing per-service deploy lock through verification and recovery. It polls for 25 minutes for a converged PRIMARY with the desired healthy running tasks, no pending work, and an explicit off result for scale-in protection on every running task. It rechecks task membership and tolerates empty retired ECS deployments. A missing result is not idle. Newer main changes or a newer promotion recorded on the active task definition supersede the candidate, including same-commit rebuilds that finish out of order. Neither the idle observation nor the deploy lock excludes direct changes outside this workflow; operators stop automatic promotion and wait for an in-flight job to finish before making manual ECS changes. A release can still start after the last idle sample, so existing task protection and shutdown drain remain necessary.

After updating the service, CI verifies the ECS deployment ID, digest-pinned task definition and runtime image digest on all required healthy tasks, and three consecutive HTTP 200 responses from the production Forest registry. The image digest can be the index or its exact Linux/amd64 manifest. If verification fails, CI restores the recorded immutable previous revision only if the failed deployment is still PRIMARY. It verifies the previous runtime digest and readiness, then fails the run. Ambiguous updates, loss of deployment ownership, and unverified rollback require operator action. Schema migrations are forward-only; preserving compatibility with the immediately previous binary is a release constraint because rolling back the image does not undo migrations.

The first rollout without the native reader requires empty clearances and
proposals on the running tasks so the old replica cannot admit new native
work. Before replacing old replicas, drain outstanding native intents and
recover retained preview locks with the old server. The new server checks the
drain and refuses enrolled protected state at startup without changing the
database schema. The new task definition omits the native reader, its volumes,
mounts, startup dependency and environment setting. Rollback still uses the
immutable previous revision.

## Stop and recover

- Set `FOREST_PROD_HOLD` to a nonempty reason to stop the Forest prod leg. Leave it absent or empty for automatic promotion. The stop is checked before AWS changes; it does not interrupt an already running deployment or rollback. It never blocks merges, dev, or Forage.
- If prod was stopped or busy, inspect the newest main run and retry its failed prod job after resolving the cause. Never retry a superseded digest to work around the freshness guard.
- The job summary records the digest, candidate and previous task definitions, idle wait, and health or rollback result. Treat a failed run reporting an unverified rollback as an incident, not permission to promote the next candidate.
