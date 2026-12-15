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

## Production native reader

`FOREST_NATIVE_WORKER` controls the production Forest task. Unset means no overlay: the next promotion removes any prior CI installer and its mounts. `data-dev` reserves only Data dev. `bootstrap` reserves Data dev, AWS and IAM Core together. A reservation does not approve any build. Disable and drain affected pipelines before changing modes.

The `data-dev` and `bootstrap` modes use one nonessential installer running the dev-verified image. The server requires its successful exit. Forest's existing blob-store bindings fetch only `native-operator/sha256/d82ed3b5b7caad820c8f619c65d5dcf41a68eb3db83c7961665ffa072004d460.tar.gz` in the private production bucket. The archive contains only `providers/` and `git-modules/`, never state, plans, credentials or application input files. Even without a clearance, the installer checks the archive digest and all five Linux amd64 packages (AWS, Cloudflare, Random, Stripe and TLS 4.4.2), executable access and permissions. One 100-second deadline covers download, unpack, checks and installation. Failure blocks startup. The server sees read-only task volumes. The embedded engine catalog and bundled provider stay separate.

For a reviewed one-use plan comparison, set only the matching deployment variable:

| Destination | Variable | Permitted source |
| --- | --- | --- |
| Data dev | `FOREST_NATIVE_DATA_DEV_CLEARANCE` | `infrastructure-data`, branch `data-dev`, with the exact build's time-limited #476 offline module exception |
| AWS | `FOREST_NATIVE_AWS_CLEARANCE` | `infrastructure-aws`, `main` at `01a7aeae8b333c9a1e1ba22f74cdb89fb2b9832c` |
| IAM Core | `FOREST_NATIVE_IAM_CORE_CLEARANCE` | `infrastructure-iam-core`, `main` at `37cf68f2d0d94ac06d1ec67882d6627abe80e1d2` |

AWS and IAM Core accept neither modules nor an offline exception. Each variable contains a Unix cutoff second, a colon and base64 of gzipped JSON. The JSON maps `previews`, `reader-reviews` and `clearances` to the exact document strings, including whitespace. This is visible deployment configuration: never include private inputs or key values. The enabled variables share 24 KiB encoded to leave room for the rest of the 64 KiB ECS task definition. Each decoded envelope is limited to 128 KiB.

Use UTC whole-second timestamps, review and clearance windows of at most 24 hours, and a cutoff no later than the earliest expiry. A replacement task within 120 seconds of the cutoff or later keeps only that destination's reservation; other destinations are independent. The cutoff controls installation, not revocation on running tasks. The installer checks the route and build identities, grant versions and document hashes before attaching the clearance digest to the route. No second object is fetched. Forest independently validates authorization before admission. Remove the variable and redeploy after the comparison. Disabling the plan pipeline remains the immediate stop.

After the first successful Data dev parity run, the separate `native-routes` mode reserves Finance, Platform dev/prod and Core dev/prod alongside Data dev, not AWS or IAM Core. This mode approves nothing by itself. Each additional route takes its own `FOREST_NATIVE_<DESTINATION>_CLEARANCE` with the exact earliest expiry and reviewed primary commit. A fresh approval selects the one reviewed combined archive, not a second download. It contains the five non-secret `route-files/<destination>.json` maps. The five `previews` strings omit `files`; compute each clearance's `approval_sha256` on the complete, compact, key-sorted JSON approval with the pinned map inserted and no trailing newline. The installer reconstructs and checks those exact bytes. Data dev retains its inline envelope. The combined installer has a 115-second deadline and its encoded evidence budget is 48 KiB. Keep each route plan-only and never set its clearance until the exact artifact, state snapshot and effective credential review are ready.

## Stop and recover

- Set `FOREST_PROD_HOLD` to a nonempty reason to stop the Forest prod leg. Leave it absent or empty for automatic promotion. The stop is checked before AWS changes; it does not interrupt an already running deployment or rollback. It never blocks merges, dev, or Forage.
- If prod was stopped or busy, inspect the newest main run and retry its failed prod job after resolving the cause. Never retry a superseded digest to work around the freshness guard.
- The job summary records the digest, candidate and previous task definitions, idle wait, and health or rollback result. Treat a failed run reporting an unverified rollback as an incident, not permission to promote the next candidate.
