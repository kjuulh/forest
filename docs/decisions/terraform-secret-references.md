---
type: Decision
title: Terraform destinations refer to org secrets by name
description: A forest/terraform@1 destination names an organisation secret per Terraform variable in its plain metadata; Forest resolves it for each run, so no secret value lives in destination metadata, Terraform state or the repository.
resource: https://github.com/understory-io/forest/blob/main/apps/forest/crates/forest-server/src/destinations/terraformv1.rs
tags: [terraform, secrets, destinations]
status: draft
generated: { by: claude-code/claude-opus-5-5, at: 2026-12-02T21:00:00Z }
---

Kasper, 2 December 2026: "be careful that we don't break the sensitive data, once we've got secret handling up and running tf, should have some way to refer to these keys etc as well".

Today a Terraform destination that needs a token (the `forest-organisation` destination's `forest_token`, a prod destination's AWS keys) holds the value itself as sensitive metadata. Each destination keeps its own copy, rotating means editing every destination, and the [org secret store](/decisions/org-secret-store.md) is not involved.

## Decision

- **A reference is plain metadata.** The key `secret.<variable>` names an organisation secret: `secret.forest_token = forest-runs-token`. The name is not secret, so it sits in `metadata`, where the provider tracks drift. `.` cannot appear in a Terraform variable name, so a reference never collides with a plain `TF_VAR_`.
- **Forest resolves it per run.** Before `init`, forest-server resolves each reference from the destination's own organisation with `SecretStore::resolve`, purpose `terraform <project>/<destination> release <id>`, and passes it as `TF_VAR_<variable>`. The value is masked in release logs. The secret's audit log records every run that used it.
- **Runners get the value, never the store.** For a runner-executed release the server resolves the reference at dispatch and sends the value in the job payload, as it sends sensitive metadata today. Runners never call the secret store.
- **Fail closed.** A missing secret, an unconfigured key provider or a resolve error fails the release before Terraform starts, naming the secret, not the value.
- **Terraform manages names, not values.** `forest_organisation_secret` (write-only `value_wo`) creates the secret, and a destination refers to it by `forest_organisation_secret.<x>.name`, which also orders the two. No value enters state.
- **Rotation is one step.** Setting a new secret version takes effect on the next run; no destination changes.

## Considered

- **A `secret_refs` field on destinations.** Cleaner typing, but it needs a proto, storage and provider schema change for what metadata already carries.
- **Resolving inside the provider** (a data source that reads a secret). Rejected: the value would land in Terraform state, and the store would need a read API for users.
- **Keeping sensitive metadata.** It stays supported, but new destinations should use references.

## Consequences

- Built after the org secret store ships (understory-io/forest#385), as its own change: `terraformv1.rs` (resolve before `init`, mask in logs), the runner dispatch path, the destination metadata schema description, the provider and site docs, and a test that the value appears in neither state nor logs.
- Then `infrastructure-forest` moves `forest_token` from sensitive metadata to `secret.forest_token`, and prod destinations can use references for AWS keys where no role is available.
