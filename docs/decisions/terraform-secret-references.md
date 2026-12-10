---
type: Decision
title: Destinations refer to org secrets by URI
description: A destination metadata value of the form secret://<org>/<name> names an organisation secret; forest-server resolves it for each release, in-process or at runner dispatch, so no secret value lives in destination metadata, Terraform state or the repository.
resource: https://github.com/understory-io/forest/blob/main/apps/forest/crates/forest-server/src/secret_refs.rs
tags: [terraform, secrets, destinations, runners]
status: stable
generated: { by: claude-code/claude-opus-5-5, at: 2026-12-02T21:30:00Z }
---

Kasper, 2 December 2026: "be careful that we don't break the sensitive data, once we've got secret handling up and running tf, should have some way to refer to these keys etc as well", and later "really build out the secret storage".

A Terraform destination that needs a token (the `forest-organisation` destination's `forest_token`, a prod destination's AWS keys) used to hold the value itself as sensitive metadata. Each destination kept its own copy, rotating meant editing every destination, the value stayed in the destination's event history, and the [org secret store](/decisions/org-secret-store.md) was not involved.

## Decision

- **A reference is a metadata value.** A value of the form `secret://<organisation>/<name>` names an organisation secret (`#<key>` selects one field of a JSON secret, see [Secret use policies, versions and metadata](/decisions/secret-use-policies.md)); the key stays the variable name: `forest_token = secret://understory/forest-runs-token`. A name follows the secret naming rules. A value that starts with `secret://` but is malformed is an error, never a literal.
- **A reference is not sensitive.** It is only a name, so listing and revealing destination metadata show the URI even under a sensitive key, and Terraform's `metadata` (where the provider tracks drift) is the place for it. References may live in events.
- **Own organisation only.** Creating or updating a destination refuses a reference to another organisation (`InvalidArgument`), and resolution refuses it again.
- **Resolved per release, on the server, just before use.** forest-server resolves every reference with `SecretStore::resolve`, purpose `release:<release id>/destination:<name>`, so each use is audited as a `resolved` org event. Drift checks resolve with `drift:<org>/<project>/destination:<name>`.
  - **In-process** (terraform@1 and every other in-process type): after the release starts and before the destination runs, so Terraform gets the value as `TF_VAR_<key>` and the AWS keys, profile and other metadata readers see it too.
  - **Runners**: at dispatch. The value goes in the job payload (`DestinationInfo.metadata`), as sensitive metadata always has, with `masked_keys` naming the resolved keys. Runners never call the store. Flux and other runner types benefit unchanged.
- **Fail closed.** A missing secret, an unconfigured key provider, a cross-organisation or malformed reference, a use outside the secret's use policy, a disabled latest version, a missing `#key`, or a resolve error fails the release before the destination starts (before `terraform init`). The error names the key and the secret, never a value.
- **Masked.** Resolved values (and each line of a multi-line value) are replaced by `***` in release logs, saved plan output, the release error and drift output, on the server and in runners that honour `masked_keys`.
- **Move, then rotate.** `DestinationService.MoveDestinationMetadataToSecret` (org admins; CLI `forest destination metadata move-to-secret`) reads a stored value on the server, sets it as a new secret and replaces it with the reference through the normal metadata update. It refuses a secret name that already exists unless `overwrite` is set, so a move cannot clobber a live secret. The value never reaches the client. The old plaintext stays in the destination's event history, so the credential must be rotated afterwards.
- **Terraform manages names, not values.** `forest_organisation_secret` (write-only `value_wo`) creates the secret, and a destination refers to `"secret://${org}/${forest_organisation_secret.x.name}"`, which also orders the two. No value enters state.
- **Rotation is one step.** Setting a new secret version takes effect on the next release; no destination changes.

## Considered

- **`secret.<variable> = <name>` keys** (this decision's first draft). Rejected: a reference then only works for Terraform variables, a key cannot be moved to a secret in place, and every metadata reader (AWS keys, Flux tokens) would need its own rule. A URI value keeps the key and works for every destination type.
- **A `secret_refs` field on destinations.** Cleaner typing, but it needs a proto, storage and provider schema change for what metadata already carries.
- **Resolving inside the provider** (a data source that reads a secret). Rejected: the value would land in Terraform state, and the store would need a read API for users.
- **Keeping sensitive metadata.** It stays supported, but new destinations should use references.

## Consequences

- Terraform state holds a value only if the project's own Terraform puts a variable into a resource or output; Forest passes it as an input variable and never writes it. A saved plan (kept between a release's plan and deploy stages, then discarded) records input variables, as it always did for sensitive metadata.
- Runners older than this change ignore `masked_keys` and do not mask runner logs; upgrade runners before relying on masking there.
- `infrastructure-forest` can move `forest_token` from sensitive metadata to a reference, and prod destinations can use references for AWS keys where no role is available.
- Reverting this change makes references reach Terraform as literal `secret://…` strings; move values back into metadata before reverting.
