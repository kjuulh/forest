---
type: Decision
title: Operators reach Terraform state through a private HTTPS origin
description: Proposed. Forest advertises a tailnet origin only to operators, with a plan credential that can read and hold its own lock but cannot write state.
resource: https://github.com/understory-io/forest/blob/main/apps/forest/crates/forest-server/src/destinations/terraformv1.rs
tags: [terraform, state, operations, security]
status: draft
generated: { by: omp/gpt-6.3-astra, at: 2026-12-15T09:25:00Z }
---

**Proposed, not deployed. Keep state off the public API.** A native OpenTofu root already has `backend "http" {}`. The missing pieces are a private path from an operator's laptop to that backend and a credential that can take a normal plan lock without permission to rewrite state.

## Trust boundary

`forest state env` calls `IssueTerraformStateCredential` over Forest's authenticated gRPC API. A user needs the organisation's Admin role. The existing app and service-account rules are unchanged: an app admitted to this RPC is restricted to its organisation; service accounts bypass membership checks. Forest resolves the project, environment and destination and audits the actor, state, scope and expiry, not the password. `pull`, `list`, `versions` and the separate administrative `unlock` still use gRPC. The network policy on the HTTP backend does not restrict those RPCs.

The proposed private path is one stable, dedicated Tailscale Serve node per environment. It terminates HTTPS on 443 and forwards only to `http://forest.internal:4041`. The last hop is **plaintext**: the node and that network are trusted with both credentials and state. No public mount, Funnel, SSH, subnet route or public DNS record. A public API path would make a leaked password sufficient from anywhere. A CLI-local proxy would duplicate the HTTP protocol and lock handling.

`FOREST_TERRAFORM_V1_OPERATOR_HOST` is an optional bare HTTPS origin, without user information, path prefix, query or fragment. Invalid configuration stops startup. It changes only the three URLs issued to operators. If unset, those still use `FOREST_TERRAFORM_V1_EXTERNAL_HOST`, as runners, jobs and in-process releases always do. This is URL selection, **not audience isolation**: the same private listener accepts all valid state credentials. A reachable proxy is not proof of Forest identity; Tailscale headers grant nothing.

## Scope and limits

The HTTP Basic password is a bearer capability. Forest checks the HMAC over the state ID, scope, expiry and principal on each request. The username is not identity. The password can be replayed by anyone with backend reachability until expiry (default one hour, maximum twelve), even after sign-out or loss of membership. Rotating the signing key revokes all credentials, including runners'. State, plan files and environment exports may contain secrets. Never log or commit them.

- Default `ro` reads only. `--write` retains the existing `rw` permissions, including writes and unlocking by ID.
- `--plan` requests `plan` with `write=false`. The server rejects both flags together. The CLI checks the granted scope before printing exports: an older server ignores the new field and returns read-only, which the CLI rejects. Older backend replicas reject the unknown signed scope.
- A plan can read, acquire a lock and release that lock. Conflict responses disclose lock IDs, so a retry and a delete check both the ID and the signed principal, which includes a fresh session ID per issuance. Even the same user with a second credential cannot claim or break the first lock. The protocol cannot tell two processes using the **same** credential apart. An unlock with that credential and its own ID is an ordinary release, not authority to force another holder out.
- Expiry does not release a lock. A lost session can block releases indefinitely. Inspect `forest state versions` and establish the holder has stopped before an admin uses `forest state unlock`. Neither the plan scope nor Tailscale constrains provider permissions: use separate read-only provider credentials. A refused state write does not undo provider actions.

## Activation and rollback

1. Roll out compatible Forest replicas with the operator override **unset**. Review the tailnet policy before joining the dedicated nodes. A wildcard `*` to `*:*` would also allow these tags; a narrower allow rule does not override it.
2. Start in dev with `tag:forest-state-dev` alone. Verify an authorised operator can reach `https://forest-state-dev.tail7b1097.ts.net`, an unauthorised peer cannot, and a request without a credential gets 401. Check TLS identity and confirm no state route appears on the public API. Only then configure that origin and test the CLI with `tofu init -reconfigure` and a locking `tofu plan` in an approved root. Verify release URLs remain internal.
3. Repeat independently for `tag:forest-state-prod` and `https://forest-state.tail7b1097.ts.net` after review. Neither address is a built-in default. To roll back, unset the override and withdraw the route; changing advertised URLs alone does not revoke a password. Account for active locks before withdrawing access.

The acceptance tests in `terraform_state_access.rs` and `terraform_state_auth.rs` exercise the URL split and scope boundary. They do not establish tailnet policy, TLS or deployment. The CLI reference covers safe use of the exports.
