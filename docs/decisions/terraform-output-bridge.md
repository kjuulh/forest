---
type: Decision
title: Share named Terraform outputs without sharing state
description: Proposed. Forest pins approved producer snapshots for a consumer plan and refuses stale or revoked inputs before apply.
resource: https://github.com/understory-io/forest/tree/main/apps/terraform-provider-forest/internal/provider
tags: [terraform, provider, outputs, approvals]
status: draft
generated: { by: openai-codex/gpt-6.3-astra, at: 2026-12-15T10:15:00Z }
---

**Replace `tfe_outputs` with a contract between two roots in the same organisation.** Give the consumer named values, never a backend credential, a state download or an organisation-wide output list. Start with the typed variables already used by the restored projects. Add a read-only `forest_outputs` data source to the [bundled provider](/decisions/terraform-provider.md) for roots that prefer the old `.values` shape. Neither interface exists today.

## What the two owners review

The producer opts in by root output name. An organisation admin records the producer's immutable project, environment, destination and root identities, export name, contract major, exact type, sensitivity and any approved projection. Default is no exports. Use explicit map keys and fields, not arbitrary code against state. Prefer new narrow root outputs when an object contains unrelated or sensitive fields. Never downgrade a sensitive parent by picking out a child.

The producer owner approves each grant to **one** consumer project, environment, destination and root in that organisation. Bind the consumer to specific names, major and projection. An admin installs it; the consumer cannot grant itself access. Require both the producer grant and the consumer binding, not a match on either. Renaming is not a grant; deletion and recreation cannot inherit one. Review narrower access even for non-secret metadata. No wildcard, ambient organisation membership, cross-org or dev-to-prod fallback. Each resolution checks current authority and records actor, job, names, versions and result without values.

| Producer | Approved projection to consider | Consumers from `restore_inputs.tf` |
|---|---|---|
| Shared | `cloudflare_zones`, keyed by needed zones | Data `data-dev` and `data`, Finance, Platform dev/prod, separately granted |
| Shared | `ecr_repository_urls` by repository; `vercel_projects` reduced to project IDs | Core dev/prod; Platform dev/prod needs ECR only from this row |
| IAM Core | Both `github_oidc_provider_*_arn` fields and `user_details.github_artifacts.arn` only | Core dev/prod |
| AWS | `backup_vault_arn` | Core dev/prod |
| AWS | `account_ids`, `management_account_id`, `cloudtrail_logs_reader_role_arn` | Platform dev/prod |
| IAM Core; Core dev and prod | `aws_accounts`; `shared_lb_certificate_validation` from each Core root | Shared, with explicit dev then prod concatenation |
| Data dev | Two gateway reader keys | Core dev only, **excluded from ordinary outputs** |

This is an inventory, not permission to publish. Shared and Core depend on each other. Keep certificate validation as independently attested input until ownership can be split. Never plan a producer on demand, follow a recursive dependency, or auto-apply downstream. Already published snapshots can be consumed without starting the other root.

## Which snapshot a plan sees

1. **Publish a reconciled head.** In a trusted control-plane operation, read the exact final state version for one root after successful apply and successful [post-apply refresh](/decisions/refresh-state-after-apply.md). Verify ownership, current head, lineage, job fence and outcome. The current refresh can warn without failing deployment. A warning, interrupted apply, intermediate state POST, preview, drift plan, manual push or import does **not** publish. Block new consumers while a producer write is in flight or an advanced head is unreconciled. Recovery requires an explicit owner-reviewed reconciliation against the current head; never silently use the previous version.
2. **Publish all names together.** Validate all contracted outputs and projections against their declared types, required keys, nullability, sensitivity and size bounds. A missing, unknown or invalid member blocks the entire snapshot. Record an immutable publication ID, contract revision, producer identity, state version and lineage identity, release attempt and time. One publication per producer head and contract revision; an identical retry returns the original receipt. Reject stale, conflicting or out-of-order publication. If the state is unchanged, reuse the receipt. No arbitrary runner-supplied values.
3. **Resolve once, before planning.** In one consistent read of all requested producers, select the latest eligible publication for each exact contract major. All names from one producer come from the same head. Pin the vector of publication IDs, state versions, contract and grant revisions, projections and secret-version references in the plan's protected provenance. Bind its digest to the plan, source and consumer. No floating `latest` during evaluation. If Shared advances from S17 to S18 halfway through a plan, every read still returns S17; the result cannot be approved or applied.
4. **Fence the deploy.** At approval and immediately before `ApplyStarted`, compare the complete vector to current heads, grants, revocations and freshness. Serialize that final check with publication, revocation and producer write admission in stable producer order. Any difference, including a newer head with identical selected values, requires a new plan. Never re-resolve and patch a saved plan. A later change cannot recall values already delivered or undo an in-flight apply. Record affected consumers and require review; revocation blocks further reads immediately.

A contract major is a schema promise, not a state serial. Incompatible type, meaning, sensitivity, rename or removal needs a new major and new grants. Run majors side by side until consumers migrate. A new value under the same schema makes a new snapshot. Keep pinned snapshots through plan expiry and audit their provenance after payload retirement. A rollback is a new reconciled publication, not moving the head backwards.

For externally operated bootstrap roots, accept only an independently approved, typed publication with producer identity, immutable source revision, monotonic generation, attestation and expiry. Its owner withdraws it before external writes. Recheck that generation, withdrawal and expiry just like a hosted head. It cannot prove the live state of an unconnected producer. If freshness is not attested, block. Do not upload IAM or management state to support this feature.

## Two consumers of the same resolver

**First path:** map a granted field to an existing variable, for example Shared's selected `cloudflare_zones` to Data's `restore_shared_cloudflare_zones` (`map(string)`). Deliver through a private per-job variable file, outside the artefact. Reject duplicate sources and type coercion. No provider or lock change. Prove an exact private comparison to the owner's frozen fixture before switching bindings.

**Proposed provider path:** the job receives a short-lived, read-only capability for its frozen manifest, not an organisation app token, personal token or state token. The proposed `registry.terraform.io/understory-io/forest` data source uses the existing generated gRPC client against a job-scoped read RPC. The server derives the consumer from authenticated job context, checks the live grant and lease, and returns only the named subset of that pinned publication. No caller-supplied project identity grants access. Don't expose a general state or latest-output endpoint.

```hcl
data "forest_outputs" "shared" {
  producer = "shared-zones" # consumer binding alias, not a workspace search
  major    = 1
  names    = ["cloudflare_zones"]
}

locals {
  zones = data.forest_outputs.shared.values.cloudflare_zones
}
```

Require selectors known at plan time. Reject deferred reads and unresolved bindings before approval. Return a typed dynamic object plus publication ID; preserve nested objects, collection kinds, nulls and number precision. Pin the provider release and lock in a reviewed change. An ordinary data source persists values in consumer plans and state. That is why this path is non-secret only.

**Sensitive outputs:** refuse them in both ordinary paths, even when requested alongside allowed fields. Keep secret material in a separately authorised secret store. For Core dev, `understory_agent_gateway_key` and `api_tracking_data_gateway_key` remain named, versioned secret inputs to `restore_data_dev_gateway_keys`, never entries in `.values`. No implicit permission from a producer grant. Require a separate consumer secret policy, check it at dispatch, and protect any consumer plan and state that can retain those values. `sensitive = true` hides display, not storage. If retention is forbidden, require an ephemeral or write-only use or do not onboard the field. Revocation cannot erase earlier copies; rotate the underlying secret.

## Review and release order

1. **Contracts and publication.** Keep grant, revocation and publication metadata in Mire. Keep typed payloads separately sealed and bound to organisation, producer and revision; no bodies in events, logs, PRs or UI. Commit the receipt and visible head together under an expected-version guard. Rebuild must respect withdrawals. Test concurrent publishers, interrupted refresh, duplicate receipt and restore to a different lineage.
2. **Plan admission and typed delivery.** Exercise Shared → Data on isolated fixtures, not a restored production backend. Prove S17/S18 consistency, denied access from a sibling environment and another organisation, no partial response, expired external snapshots, revocation between approval and dispatch, and no secret in diagnostics. Roll back by stopping admission and reviewing a fresh plan from a newly attested input, never by falling back automatically.
3. **Provider ergonomics.** Add the scoped RPC, generated client, data source and examples together. Compare typed results to the adapter for the same publication, including nested maps and absent keys. Verify a job token cannot list, publish, mutate, read state or fetch a different manifest. Reject apply-time reads. Ship only after those checks pass.
