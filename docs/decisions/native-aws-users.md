---
type: Decision
title: AWS credentials for native OpenTofu roots
description: Proposed. Each destination has separate IAM users for plans and approved applies; the root's providers assume the target roles.
resource: https://github.com/understory-io/forest/blob/main/apps/forest/crates/forest-server/src/destinations/terraformv1.rs
tags: [terraform, aws, secrets, approvals]
status: draft
generated: { by: openai-codex/gpt-6.3-astra, at: 2026-12-15T21:42:00Z }
---

**Keep the provider's `assume_role` call. Do not share the old `holdbar-iac` key.** This is an opt-in exception for reviewed native roots, not a change to component deployers or a replacement for their task roles. No new identity broker. Forest still authenticates the submitter independently. A CI submission does not receive AWS credentials.

## What the boundary buys

One dedicated destination per project and environment. In IAM account `763173895271`, give each destination two programmatic users. Each has only `sts:AssumeRole` to an explicit list of target role ARNs for its phase. No console login, group, key management or direct service grants. A caller can omit a session policy; one user spanning environments would let any holder of that key choose the production role. A source user policy also does **not** limit the permissions of an assumed role.

| Core dev job | Source user | Target in `115578597962` |
|---|---|---|
| Reviewed preview, release plan, drift, post-apply verification | `forest-iac-core-dev-plan` | `ForestNativeCoreDevPlan`, inventory reads, no role chaining or passing |
| Saved plan after approval only | `forest-iac-core-dev-apply` | `TrustedEntity_HoldbarIAM` |

Use the existing `TrustedEntity_UnderstoryIAM` for accounts that use that family, not a name inferred from the branch. Verify every account, trust policy, role policy and alias with the account owner. The [IAM account map](https://github.com/understory-io/infrastructure-iam-core/blob/9ae0e6ba63da1e5a35ec2722e5978052823fdf10/providers.tf) is evidence of intended targets, not evidence of effective permissions. Multi-account roots need an explicit alias map and review of the union reachable with one key. Do not include production in a dev binding. Roots without AWS need neither user.

**Bootstrap comparison.** Keep an independent recovery path for AWS, IAM Core and the platform running Forest. Before activating either bootstrap reader, restore its committed head independently and record `recovered_state_version` and `recovered_state_sha256` in the reader review. A drill against a pre-upload copy does not qualify. Review all 14 account-to-plan-role pairs in `bootstrap_assume_only_by_account` against the approved `plan_role_arns`. Neither a singleton role nor destination metadata may supply this map. Use only `forest-iac-aws-plan` or `forest-iac-iam-core-plan` for the corresponding `main` branch. The IAM Core comparison expects exactly the two output updates `data_analyst_user` and `user_details` in addition to the reviewed resource changes. It never publishes their values. No bootstrap comparison authorizes a writer.

For the comparison approval, set `bootstrap_outputs_sha256` to the SHA-256 of the full output inventory from the reviewed local refresh. Use a UTF-8 JSON array sorted by output name, compact sorted object keys and no trailing newline. Each row has `actions` from `output_changes`, the output `name`, and `sensitive` and `type` from `planned_values.outputs`. Include no-ops. This checks shape and actions, not equality of confidential values.

**Cost and risk:** these are long-lived source keys. Code running with one can copy it. A member-account TrustedEntity role may have administrator privileges, including the ability to change IAM or reach other accounts. This is account-level authority, not resource isolation. Require account-owner sign-off on that reach, including onward trusts, or use a narrower dedicated apply role. Hold the binding if isolation cannot be proved. Neither log masking nor a one-hour role session revokes a copied key.

## Dispatch contract, not ordinary destination metadata

1. An admin binds immutable organisation, project, environment and destination identities, allowed source, runner pool, alias/region/account map, two role sets and two credential references. Create one [organisation secret](/decisions/org-secret-store.md) per user, e.g. `secret://understory/forest-iac-core-dev-plan`. Each version is one JSON object with `access_key_id` and `secret_access_key`. Require **only** the exact `destination:core-dev` selector at creation. [Use policies](/decisions/secret-use-policies.md) match **any** selector, not all. Reject empty, wildcard or additional selectors.
2. Reserve these secrets for native AWS use and the specified phase in the resolver. Refuse all generic resolution paths, including ordinary metadata, field selectors, integrations and other projects targeting the same destination. A name match alone is insufficient. Today's [metadata resolver](/decisions/terraform-secret-references.md) can resolve both references and forward values as Terraform variables before a stage runs. **Do not configure the keys there.** Reject conflicting static credentials, `aws_credentials=server`, destination `aws_role_arn`, inherited profiles and container/instance credentials. No fallback.
3. Admit only reviewed code, pinned modules/providers and an isolated runner with restricted network and no shared writable home. A trusted stage claim, not HCL or a stage label, selects the phase. Record the binding revision, secret identities, policy revisions and current version numbers with the plan. Read the writer's metadata only for a deployable proposal. Never decrypt it for a preview, plan or drift check. Revalidate at approval and dispatch; a changed, replaced, disabled or missing secret requires a new plan. Check the approved plan digest, state head, lease and fence before releasing the writer to the deploy job. Reject ungated paths.
4. Fetch one pair into the isolated process as `AWS_ACCESS_KEY_ID` and `AWS_SECRET_ACCESS_KEY`, never `TF_VAR_*`, source, backend config, assignment metadata, arguments or evidence. Mask both fields individually. Destroy the process environment and private files before verification using the reader. Audit secret **identity/version**, role, release attempt and outcome; use a traceable role session name. A rotation or cancellation after dispatch cannot recall credentials already delivered.

## Keep the reviewed plan

Keep default, `aws_us_east_1` and `dr` providers and their regions. Adapt only their role selection. Pass a server-derived [ephemeral provider input](https://opentofu.org/docs/language/values/variables/#ephemerality) on both invocations; an ordinary variable is frozen into the saved plan. Pin **both** role maps before review. No role comes from an untrusted request. Example for the default provider only:

```hcl
variable "forest_role_arn" {
  type      = string
  ephemeral = true
  nullable  = false
}

provider "aws" {
  region              = var.aws_region
  allowed_account_ids = [var.aws_account_id]
  assume_role {
    role_arn = var.forest_role_arn
  }
}
```

The provider assumes the role directly from the user. Forest does not first assume a destination role. Verify the source identity and expected effective STS account **and role** for each alias, not merely the region or `allowed_account_ids`. Hold roots where identity-dependent expressions would change the approved operations. Prove with OpenTofu 1.13.11 and the locked provider that a saved plan can run with only this provider input and credentials changed, with no replanning, credential capture or second hop.

## IAM change, activation and rotation

**Bootstrap proposals:** `aws` and `iam-core` each need their own successful terminal parity receipt and a fresh, pinned `main` artifact for a separate, expiring proposal. The proposal rechecks the measured state head and exact saved plan before resolving the writer. The backend checks the signed head version and SHA-256 again while acquiring the state lock; matching Terraform serial and lineage alone do not suffice. Each phase uses only `forest-iac-<destination>-plan` or `forest-iac-<destination>-apply`, with policy exactly `destination:<destination>`. Neither terminal parity nor installation of the route approves an apply. AWS admits only the in-place resend of the currently enabled cross-account Backup setting; IAM Core admits only the seven reviewed reader policy swaps. Other resource or output changes are refused.

**Bootstrap proposal interruption:** keep the pipeline disabled and the destination frozen. Compare the latest private state read-back, the approved actions and successful CloudTrail writes. Check the original worker is gone and reconcile any missing state with the owner before releasing an abandoned lock. Never replay a partial apply. Require a fresh comparison and approval.

- **IAM review first, no keys.** In `infrastructure-iam-core`, use plain users like `gift-card-pause-agent.tf`, not `modules/user` (creates key material). Guard the IAM and DEV account IDs. Give each user one ARN and deny assumption elsewhere. Create the DEV reader trusting only the plan user; start with `ViewOnlyAccess` and deny chaining and `iam:PassRole`. It is not proof of full refresh coverage. Review missing read actions by resource, never promote the plan to the writer. Leave the existing TrustedEntity trust untouched. If it does not delegate to this IAM account, require a separate target-owner change for the precise principal. No production, shared user, task role, key, password or credential output changes.
- **Runner and root reviews next.** Enforce the resolver and stage boundaries before provisioning even a plan key. Test another project on the same destination, a recreated destination, forged phase, alternate metadata reference, disabled key and wrong alias. Require denials before credentials reach the job. Prove that the reader cannot assume the writer directly or through the plan role. Compare a complete refreshed plan. Do not provision an apply key until parity, independent approval and the cutover gate. Never use a partial plan as proof.
- **Rotate each user separately**, at most every 90 days and immediately on suspicion. The credential custodian pauses admission and drains that phase, creates a second key outside IaC, verifies the expected identity privately, then atomically replaces the whole pair under the same restricted policy. Only the latest Forest version has a value. Invalidate parked plans. Verify through the matching authorised path without an infrastructure change, deactivate the old AWS key, audit CloudTrail and remove it after the session window. On a failed rotation, keep admission stopped; any replacement is another version, never automatic fallback.
- **Emergency stop:** freeze both phases, disable the Forest version and AWS key, cancel work and have the target owner revoke outstanding role sessions or contain access until expiration. Revoking sessions on a shared TrustedEntity role can affect other users. Reconcile any started apply before retrying. To retire, remove keys and grants before users; preserve the audit trail.
