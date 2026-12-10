---
type: Decision
title: Operators reach a project's Terraform state through the public API host
description: Proposed. forest-server also serves the terraform@1 state backend under a path on its public HTTPS host, and operator credentials (forest state env) point there, so state commands no longer need a host on Forest's network; runner credentials keep the internal address.
resource: https://github.com/understory-io/forest/blob/main/apps/forest/crates/forest-server/src/destinations/terraformv1.rs
tags: [terraform, state, operations, security]
status: draft
sources:
  - id: platform-forest
    title: infrastructure-platform forest.tf (Forest's ECS service, listeners and load-balancer rules)
    resource: https://github.com/understory-io/infrastructure-platform/blob/main/forest.tf
generated: { by: claude-code/claude-opus-5-5, at: 2026-12-04T16:26:38Z }
---

**Proposed: serve the state backend's routes on the public HTTPS listener as well, under `/terraform/v1/state/`, and give operator credentials a separate public base URL. Runner and in-process credentials keep the internal address.** This is a security decision for Kasper: it exposes an endpoint that serves state documents, which hold secrets in plaintext, to the internet. It is protected by the same signed, scoped, short-lived credentials.

## Context

`forest state env` issues a short-lived, state-scoped HTTP-backend credential (org admin only, read-only by default, at most 12 h) and prints `TF_HTTP_*` exports. The address it prints is `FOREST_TERRAFORM_V1_EXTERNAL_HOST`, which in production is `http://forest.internal:4041`, with the comment "Terraform v1 protocol isn't publicly exposed yet"[^platform-forest]. The state router runs on its own listener (port 4041), and only ports 4040 (gRPC) and 4042 (HTTPS: OCI registry, health) sit behind the load balancer[^platform-forest]. So `state rm`, `import` and `force-unlock` work only from a host on Forest's network. In December 2026 the crowdin-sync rollback plan depended on an admin with such access.

`pull`, `list`, `versions` and `unlock` already work over gRPC from anywhere.

## Options

1. **Public route (proposed, smallest).** Mount `TerraformV1Server::router` on the 4042 router under a prefix. Add `FOREST_TERRAFORM_V1_OPERATOR_HOST` (defaulting to the external host), used only by `issue_terraform_state_credential`. Add a host-header rule on the load balancer, or reuse the registry domain. Credentials are already HMAC-signed over state, scope, expiry and principal, issuing them needs org admin and is audited, and the server caps their lifetime at 12 h (`MAX_OPERATOR_TTL`), whatever the client asks for. Cost: one server PR and one infrastructure-platform change. Risk: a leaked operator credential is usable from anywhere until it expires.
2. **CLI proxy over gRPC.** A `forest state exec -- tofu ...` that runs a local HTTP backend shim and forwards each GET/POST/LOCK/UNLOCK over a new streaming gRPC call. The surface stays on the authenticated gRPC API, but it is a new RPC, a local proxy and lock semantics to mirror. Larger.
3. **More gRPC operations** (`state rm`, `import` over gRPC, run server-side). Forest would have to run tofu for an operator with the project's provider credentials. Largest, and it widens what the server does on request.

## Recommendation

Option 1, behind an explicit operator-host setting, so it stays off until infrastructure-platform sets it. Add rate limiting on failed credential checks on that route. Note that a read-write operator credential can rewrite state, so keep the short default TTL (1 h).

[^platform-forest]: infrastructure-platform `forest.tf`, read 2026-12-04.
