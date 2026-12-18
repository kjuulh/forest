---
type: Architecture
title: Security findings
description: Every known security finding in forest and forage from the December 2026 audits - what is wrong, where, who can trigger it, how to fix it and its status.
resource: https://github.com/understory-io/forest
tags: [security, audit, findings]
status: stable
generated: { by: claude-code/claude-opus-5-5, at: 2026-12-18T14:00:00Z }
---

# Security findings

Two independent read-only audits of the monorepo at `fd2755de` ran on 18 December 2026: one by a
deepseek agent (the `D*` source ids) and one by a Claude agent (`C*`, `H*`, `M*`, `L*`). Every
critical and high finding was then re-verified adversarially by a separate read-only review against
the same commit, which also settled its production severity. Nothing was built, run or sent to a
live host. `Severity` marks `verified` where that re-review confirmed both the finding and its
severity, and `unverified` where the severity is only as the reporting audit gave it.

Every finding here is a risk found by code review, not an incident. For the findings about reading
or enumerating user or tenant data (SEC-18, SEC-42 and SEC-45), it was confirmed that no personal
data leaked.

Production context, from the deployment definition in `infrastructure-platform`:

- `FOREST_DISABLE_IN_PROCESS` is unset, so destinations execute inside forest-server. Decided
  2026-12-18: every destination job moves to isolated job execution in a single-use VM/microVM
  unit; see SEC-02.
- `FOREST_REGISTRATION_EMAIL_DOMAIN_REGEX` is unset, so sign-up is not domain-restricted. A
  stop-gap that restricts sign-up to `understory.io` addresses exists as `infrastructure-platform`
  PR #316 (branch `forest/restrict-signup-domain`); as of 2026-12-18 it is open and not merged.
- Any signed-in user can create an organisation and become its admin. "Org member" therefore means
  "anyone who registers".

This page records issues, not attacks: no exploit payloads or attack steps, and no secret values.
The two committed test keys are named by path and type only.

`Status` is `open`, `fix in progress: <PR>`, `partial: <what is covered>`,
`design in progress: <what is being designed>` or `fixed: <PR>`. When a fix merges, change the row
in the table and the finding's section to `fixed: <PR>`; leave the `Id` and the source ids alone so
references stay stable.

| Id | Finding | Severity | Area | Status | Sources |
|---|---|---|---|---|---|
| SEC-01 | Flux destination git settings reach git unchecked: shell injection and git option injection | critical (verified) | runner · flux@1 | fix in progress: #672 (`fix/flux-git-injection`) | C1, D1 |
| SEC-02 | Tenant Terraform runs in the server process and can borrow the server's AWS role | critical (verified) | server · terraform@1 isolation | design in progress: isolated job execution, single-use VM/microVM per job (#674) | H6 |
| SEC-03 | Flux writes deployment file names unvalidated (path traversal) | high (verified) | runner · flux@1 | partial: file names in #672; metadata joins open | D3, H4 |
| SEC-04 | `LinkOAuthProvider` trusts the caller's provider identity | high (verified) | authn · identity linking | open | H3 |
| SEC-05 | Email login accepts an unverified address claim | high (verified) | authn · OAuth and magic-link login | open | D7, H2 |
| SEC-06 | App tokens pass every org-admin check, and any member can mint one | high (verified) | authz · app tokens | open | D2, H1 |
| SEC-07 | Component object keys collide after sanitising | high (verified) | storage · component publishing | open | H5 |
| SEC-08 | Account deletion leaves working credentials | medium (verified) | authn · account lifecycle | open | D6 |
| SEC-09 | Access tokens are session-unbound 90-day JWTs and `Logout` does nothing | medium (verified) | authn · session lifecycle | open | D5, M1 |
| SEC-10 | forage compute gRPC is unauthenticated on every interface | low–medium (verified) | forage · compute API | open | D8 |
| SEC-11 | `ResolveSecret` is not org-scoped (the service key is already global) | low (verified) | authz · secrets | open | D4 |
| SEC-12 | MFA is not enforced on the OAuth login path | medium (unverified) | authn · MFA | open | D11 |
| SEC-13 | TOTP verification is replayable, racy and unthrottled | medium (unverified) | authn · MFA | open | D24, M2 |
| SEC-14 | No rate limiting on the auth surface; `Login` timing can reveal account existence | medium (unverified) | authn · abuse | open | D12, L2 |
| SEC-15 | PAT scopes are stored but never enforced | medium (unverified) | authz · personal access tokens | open | D10, M3 |
| SEC-16 | `components:publish` covers the whole `RegistryService` prefix | medium (unverified) | authz · client tokens | open | D9 |
| SEC-17 | Forage webhook URLs are SSRF-able and responses are echoed | medium (unverified) | forage · integrations | open | D13, M5 |
| SEC-18 | Forage directory lookup resolves users in any tenant | medium (unverified) | forage · directory API | open | M4 |
| SEC-19 | The OCI registry serves private components unauthenticated | medium (unverified) | registry · OCI | open | D16, L3 |
| SEC-20 | Members can reveal admin-set destination credentials | medium (unverified) | authz · destinations | open | D14 |
| SEC-21 | Artifact staging is capability-only | medium (unverified) | authz · artifacts | open | D17, L5 |
| SEC-22 | Page sizes and upload sizes are unbounded | medium (unverified) | server · listings and uploads | open | D15, L4 |
| SEC-23 | Server-stream tasks outlive their clients | medium (unverified) | server · gRPC streaming | open | M6 |
| SEC-24 | Avatar upload decodes unbounded images | medium (unverified) | forage · web | open | M7 |
| SEC-25 | The org private SSH key is loaded into jobs that run PR code | low (unverified) | CI | open | D18 |
| SEC-26 | Flux `reconcile_url` is POSTed with no allowlist | low (unverified) | runner · flux@1 | open | D20 |
| SEC-27 | `authz_coverage` accepts marker strings that no longer exist | low (unverified) | CI · guardrail | open | D21 |
| SEC-28 | Workflow-level `packages: write` is inherited by PR jobs | low (unverified) | CI | open | D22 |
| SEC-29 | Two RSA private keys are committed as test fixtures | low (unverified) | test fixtures | open | D23 |
| SEC-30 | Third-party Actions are pinned to mutable tags where they hold deploy secrets | low (unverified) | CI | open | D26 |
| SEC-31 | Forage's auxiliary cookies lack `Secure` | low (unverified) | forage · web session | open | D19, L5 |
| SEC-32 | Token secrets have no length floor | low (unverified) | config · tokens | open | D25, L5 |
| SEC-33 | `tofu` is owned by the runtime user | low (unverified) | packaging · image | open | L1 |
| SEC-34 | Login, sign-up and magic-link forms have no CSRF token | low (unverified) | forage · web | open | L5 |
| SEC-35 | The enforced CSP has no `script-src` | low (unverified) | forage · web | open | L5 |
| SEC-36 | `/avatars/{identifier}` redirects to a user-set URL | low (unverified) | forage · web | open | L5 |
| SEC-37 | A now-empty forage role list leaves the cached roles in place | low (unverified) | forage · authz cache | open | L5 |
| SEC-38 | Members can disable admin-created apps; nothing guards the last admin | low (unverified) | authz · apps and memberships | open | L5 |
| SEC-39 | `CreateDestination` skips the GitHub-modules admin check `UpdateDestination` enforces | low (unverified) | authz · destinations | open | L5 |
| SEC-40 | The flux webhook signature is replayable | low (unverified) | webhooks | open | L5 |
| SEC-41 | User refresh-token rotation is non-atomic with no reuse detection | low (unverified) | authn · tokens | open | L5 |
| SEC-42 | User search and `GetUser` could expose other users' profiles | low (unverified) | authz · users | fix in progress: #671 (`fix/users-search-authz`) | L5, known (excluded from both audits) |
| SEC-43 | Remote-runner log masking misses sensitive raw metadata | low (unverified) | runner · logging | open | L5 |
| SEC-44 | CLI vendoring can overwrite the consumer's own `*.cue` files | low (unverified) | cli · vendoring | open | L5 |
| SEC-45 | `GetOrganisations`, and `GetUser` probing by email or provider, cross tenants | low (unverified) | authz · users and organisations | open | L5 |

The Claude report bundled several unrelated items under its `L5`; they are one row each here, and
each keeps `L5` as its source. Three of its items merged into the row that already covered the same
issue: the artifact-staging item into SEC-21, the key-length item into SEC-32 and the OAuth-state
cookie into SEC-31. Within the table, `verified` rows use the production severity from the
adversarial re-review, and every other row's severity is the reporting audit's; where the two
audits gave one issue different severities, the row takes the higher of the two, which is what
SEC-13, SEC-14, SEC-19, SEC-21 and SEC-22 do.

## Findings

### SEC-01 — Flux destination git settings reach git unchecked

- **What.** A `forest/flux@1` destination takes its git SSH key path and clone URL from destination metadata. The key path is interpolated into the shell command git runs for SSH, and the URL reaches `git clone` with neither a scheme allowlist nor an end-of-options separator, so metadata chooses a command that runs as the runner — or as forest-server itself when the destination runs in-process.
- **Where.** `apps/forest/crates/forest-runner/src/destinations/fluxv1.rs`, `apps/forest/crates/forest-server/src/destinations/fluxv1.rs`, `apps/forest/crates/forest-server/src/scheduler.rs`, `apps/forest/crates/forest-features/src/commands/create_destination/grpc.rs`.
- **Who.** Any organisation member: creating or updating a destination requires admin only when phase credentials are present. On a shared deployment the process that runs the command holds other destinations' git and webhook secrets, and in production it is forest-server, which holds the token-signing secret, the database URL and the ECS task role.
- **Fix.** Never build the SSH command by interpolation — use a fixed wrapper or shell-quote the path, and take the key from an operator-controlled location; allow only `https://`, `ssh://` and scp-style hosts for the URL, put `--` before it, and set `GIT_ALLOW_PROTOCOL` as the module mirror already does. Decided 2026-12-18: fix in progress as #672 (`fix/flux-git-injection`).
- **Legitimate users.** No, in the stated scope: a destination that uses an in-metadata key path or a non-allowlisted URL is refused, which is the intent.

### SEC-02 — Tenant Terraform runs in the server process and can borrow the server's AWS role

- **What.** Terraform destinations execute in the forest-server process as the same user (the in-process executor is on by default, and it is on in production). Code runs at plan time, before any approval, and although the child's environment is cleared, an unprivileged child can still read the parent's environment through `/proc`; separately, `aws_credentials = "server"` hands the destination the server's ECS container credentials and is only member-gated.
- **Where.** `apps/forest/crates/forest-server/src/destinations/terraformv1.rs`, `apps/forest/crates/forest-features/src/commands/create_destination/grpc.rs`, `apps/forest/crates/forest-server/src/scheduler.rs`, `apps/forest/crates/forest-server/src/cli/serve.rs`.
- **Who.** Any organisation member who can create a destination and release to it. The impact equals SEC-01's: the server's token-signing secret, database URL and task role.
- **Fix.** Isolate the job so it cannot read the server's environment, hold the task role or reach the shared task network. Decided 2026-12-18: isolated job execution, with every destination job (Terraform and flux) in its own single-use VM/microVM unit; the design is #674, proposed and under review. There are no interim gates. The Terraform state backend is reached over TLS on the existing ALB. No credential gate substitutes for that isolation: providers and external data sources execute during validation and plan and `local-exec` during apply, all under the worker's identity; a legacy `HOME` can expose shared AWS and git configuration; module downloads inherit the process environment; the shared task network reaches the instance metadata service and internal services; and the built-in Terraform runs only embedded, because the remote runner binary registers Flux alone. A credential gate would narrow who can choose the server's identity, but it closes none of those gaps, which is why none is added in the meantime. See [Release runners](/decisions/release-runners.md).
- **Legitimate users.** Unchanged for a destination that brings its own credentials. One that relies on the server's identity today — which the docs present as an option for trusted deployments, and which no production destination uses — must supply its own credentials or run on the isolated job.

### SEC-03 — Flux writes deployment file names unvalidated

- **What.** The flux destination writes each deployment file to a path built by joining the stored file name onto the temp directory, with no check that the name is a relative path of ordinary components. An absolute name replaces the path entirely and `..` escapes the directory, so a crafted artifact file name writes anywhere the runner (or server) user can; the same handler also joins unwritten metadata (`namespace`, `cluster_name`, `local_path`) before directory deletion and file writes.
- **Where.** `apps/forest/crates/forest-runner/src/destinations/fluxv1.rs`, `apps/forest/crates/forest-grpc-mapping/src/artifacts.rs`, `apps/forest/crates/forest-features/src/commands/upload_artifact/mod.rs`, `apps/forest/crates/forest-features/src/queries/get_stored_artifact/mod.rs`. The Terraform staging path already rejects non-normal components (`apps/forest/crates/forest-server/src/destinations/terraformv1.rs`); flux does not.
- **Who.** An authenticated user who uploads an artifact and releases it to a flux destination (releasing needs only membership of an annotating org).
- **Fix.** Reject absolute names and `..` at upload, re-validate every component as normal before the join, restrict the metadata values to DNS labels, and drop server-side `local_path`. #672 confines deployment file names to staging when they are uploaded, which covers the file-name half; it does not touch the `namespace`, `cluster_name` or `local_path` metadata joins, so that half stays open. Decided 2026-12-18: fix in progress as #672.
- **Legitimate users.** No: real artifact file names are relative paths with normal components.

### SEC-04 — `LinkOAuthProvider` trusts the caller's provider identity

- **What.** `LinkOAuthProvider` stores whatever provider id and email the caller sends, checking only that the caller may act for the target user. Nothing proves the identity came from the provider, so a user can attach a provider identity that belongs to someone else.
- **Where.** `apps/forest/crates/forest-server/src/grpc/users.rs`, `apps/forest/interface/proto/forest/v1/users.proto`, `apps/forest/crates/forest-server/src/services/release_author.rs`.
- **Who.** Any signed-in user, over gRPC directly; forage calls the same RPC with the user's own token. The victim's next login through that provider resolves to the attacker's account, and this works on a victim who already has an account, as long as they have no identity for that provider yet.
- **Fix.** Make the RPC service-account-only, called by forage after a verified provider callback.
- **Legitimate users.** No: legitimate links are made by forage after the provider callback, so moving the call behind the service account changes nothing users see.

### SEC-05 — Email login accepts an unverified address claim

- **What.** Users can attach any address they can name, stored unverified, and the OAuth and magic-link login paths resolve a user by email without requiring the matching row to be verified, then link the provider identity to it. Whoever claims an address first therefore receives the next provider or magic-link login for it.
- **Where.** `apps/forest/crates/forest-server/src/grpc/users.rs`, `apps/forest/crates/forest-server/src/repositories/users.rs`, `apps/forest/crates/forest-server/migrations/20250622092446_initial.sql`.
- **Who.** Anyone who can register: they claim an address before its owner signs up, then share every session the owner performs, while the owner can never register that address. The attacker logs in with their own verified address, so requiring email verification elsewhere does not help.
- **Fix.** Auto-link by email only when the existing address row is verified, and require the provider's address to be one the provider marks verified.
- **Legitimate users.** Yes, narrowly: an unverified address that matches an existing account stops resolving, so that first login creates a new account instead of linking.

### SEC-06 — App tokens pass every org-admin check, and any member can mint one

- **What.** The single org-access gate returns success for an app actor whenever the app belongs to the organisation, ignoring the role the caller asked for; app tokens also carry no scopes, so the client-token allowlist never applies. Admin-only RPCs that do not explicitly carve app actors out — secrets, Terraform state credentials, OAuth apps, rule sets, event sinks, destination credentials — are therefore open to them. A plain member can create an app and mint a token, and the token stops being tied to the creator's membership.
- **Where.** `apps/forest/crates/forest-server/src/grpc/authorize.rs`, `apps/forest/crates/forest-server/src/grpc/auth_layer.rs`, `apps/forest/crates/forest-features/src/commands/create_app/grpc.rs`, `apps/forest/crates/forest-features/src/commands/create_app_token/grpc.rs`, `apps/forest/crates/forest-server/src/grpc/secrets.rs`, `apps/forest/crates/forest-server/src/grpc/terraform_state.rs`, `apps/forest/crates/forest-server/src/grpc/oauth_apps.rs`.
- **Who.** Any organisation member. With the token they can read or delete org secrets, obtain a read-write Terraform state credential (editing infrastructure state outside the release path), repoint event sinks, rewrite rule sets, or change an OAuth app's redirect targets; the token survives their removal from the org.
- **Fix.** Deny app actors the admin role the way the visibility and policy checks already do (or re-check the creating admin's membership on every use), and subject app tokens to the client-token scope allowlist.
- **Legitimate users.** Yes: apps that legitimately act as admins must be given a role or an admin-created token explicitly.

### SEC-07 — Component object keys collide after sanitising

- **What.** Object keys are built by sanitising organisation, component and version strings, and the sanitiser maps distinct names onto the same key while organisation and version names are not validated. Two different organisations (or a trailing-dot version) can therefore address the same stored objects, and a publish under one overwrites the other's files.
- **Where.** `apps/forest/crates/forest-infrastructure/src/ports/object_store.rs`, `apps/forest/crates/forest-domain/src/components/commands.rs`, `apps/forest/crates/forest-features/src/commands/create_organisation/mod.rs`, `apps/forest/crates/forest-server/migrations/20250622092446_initial.sql`.
- **Who.** Any user, via an organisation they create. Consumers of the real component then receive the attacker's CUE, and versions lose their immutability.
- **Fix.** Validate organisation, component and version names (a DNS-label pattern and strict semver) with database `CHECK` constraints, or key objects by the immutable upload id. Existing names that do not fit the pattern need an audit.
- **Legitimate users.** Yes, only for odd existing names: today's names that already sanitise to something else must be checked; names inside the pattern are unaffected.
- **Combination.** With SEC-44, where CLI vendoring can overwrite the consumer's own files, a collision reaches a consumer's `forest.cue`. That combination is why the two are raised toward high.

### SEC-08 — Account deletion leaves working credentials

- **What.** Deleting a user revokes sessions and deletes the `users` row, but personal access tokens, provider identities, email rows and organisation memberships live in tables with no foreign key to `users` and are left behind. The token lookup never joins `users`, and organisation access is read from the membership rows.
- **Where.** `apps/forest/crates/forest-server/src/services/users.rs`, `apps/forest/crates/forest-server/src/repositories/users.rs`, `apps/forest/crates/forest-server/src/grpc/auth_layer.rs`, `apps/forest/crates/forest-server/migrations/20250622092446_initial.sql`.
- **Who.** A user deleting their own account (or an operator deleting one): the account keeps working through its PATs and memberships, and its address stays claimed so its owner cannot re-register.
- **Fix.** Delete or tombstone tokens, identities, emails and memberships in the same transaction as the user, or cascade and check a `deleted_at` in the token and membership lookups.
- **Legitimate users.** No: a deleted account was already meant to be gone.

### SEC-09 — Access tokens are session-unbound 90-day JWTs

- **What.** Access tokens are signed JWTs with a 90-day lifetime, verified by signature and time claims only; the session id they carry is never resolved against the session rows. `Logout` is unimplemented, so password changes and account deletion revoke session rows that nothing consults on the request path.
- **Where.** `apps/forest/crates/forest-server/src/tokens.rs`, `apps/forest/crates/forest-server/src/grpc/auth_layer.rs`, `apps/forest/crates/forest-server/src/grpc/users.rs`, `apps/forest/crates/forest-server/src/services/users.rs`.
- **Who.** Anyone who obtains a token — from a shared machine, a log, or a compromised client — who keeps full access as that user for up to 90 days, across a password change or account deletion. The only lever today is rotating the server secret, which signs everyone out.
- **Fix.** Resolve the session id on the request path (one indexed lookup, cacheable) or shorten the access token to minutes and let the refresh token be the only long-lived credential, and implement `Logout`.
- **Legitimate users.** Yes, mildly: sessions refresh more often.

### SEC-10 — forage compute gRPC is unauthenticated on every interface

- **What.** forage serves its compute service — apply, delete and watch rollouts — on all interfaces with no authentication, and takes the target namespace and the resources from the request. The scheduler behind it is in-memory today, so the immediate impact is forged or lost rollout state and unbounded memory use rather than cluster changes, but the API itself is wide open.
- **Where.** `apps/forage/crates/forage-server/src/serve_grpc.rs`, `apps/forage/crates/forage-server/src/main.rs`, `apps/forage/crates/forage-server/src/compute_grpc.rs`, `apps/forage/crates/forage-core/src/compute/mod.rs`.
- **Who.** Anyone who can reach the port. Whether the port is exposed is a deployment question — the repository's manifests do not publish it, so the exposure is conditional.
- **Fix.** Require the forest service-account token in an interceptor (or bind to a private interface or socket) and bind a namespace to its caller.
- **Legitimate users.** No, once the caller presents the expected token.

### SEC-11 — `ResolveSecret` is not org-scoped

- **What.** `ResolveSecret` is the only RPC that returns plaintext secrets. It requires a service account but does not bind that account to an organisation, and it lets the caller choose the purpose the use policy matches, so the default empty policy passes. The adversarial re-review found no separate finding here: the service-account key is a single global value that already reaches everything it is presented for, so org-scoping this one RPC changes nothing on its own.
- **Where.** `apps/forest/crates/forest-server/src/grpc/secrets.rs`, `apps/forest/crates/forest-server/src/grpc/authorize.rs`, `apps/forest/crates/forest-server/src/cli.rs`, `apps/forest/crates/forest-server/src/grpc/auth_layer.rs`.
- **Who.** Anyone holding the deployment's service-account key: an operator environment, a leaked deploy secret, or a compromised peer.
- **Fix.** Split the service identity later so that each caller has a key bound to the organisations it may resolve, and require a non-empty use policy on anything a service account may resolve.
- **Legitimate users.** No, when the replacement key is provisioned for the same organisations.

### SEC-12 — MFA is not enforced on the OAuth login path

- **What.** Password login checks the user's MFA setting and returns a challenge; the OAuth login path issues a session and tokens directly without consulting MFA, so a user with MFA enabled skips the second factor whenever they sign in through a provider.
- **Where.** `apps/forest/crates/forest-server/src/grpc/users.rs`.
- **Who.** Anyone with the provider credential (or a live provider session on a shared machine) gets full tokens for an MFA-protected account.
- **Fix.** Apply the same MFA gate as password login — challenge the session and only issue tokens after verification.
- **Legitimate users.** Yes: an MFA-protected user signing in through a provider now has to supply a code, which is the point.

### SEC-13 — TOTP verification is replayable, racy and unthrottled

- **What.** MFA session tokens are consumed with a read followed by a separate delete, TOTP codes are accepted for the whole ±1-step window with no record of the accepted step, and nothing throttles attempts. Concurrent verifications of one session token can therefore test many codes per password login, and an accepted code can be replayed inside its window.
- **Where.** `apps/forest/crates/forest-server/src/grpc/users.rs`, `apps/forest/crates/forest-server/src/services/users.rs`.
- **Who.** Someone who already knows the password: they race the verification to test several codes per login, and replay a captured code for the rest of its window.
- **Fix.** Consume the session token atomically (delete returning), record each MFA row's last accepted step and refuse an equal or lower one, and limit attempts per user.
- **Legitimate users.** No: one code per step still works.

### SEC-14 — No rate limiting on the auth surface

- **What.** forest-server has no request rate limiting or login throttling anywhere — not in the gRPC layer, not in the handlers — so password login, registration and the device-login poll are unmetered. Login also returns before the password hash runs for an unknown account, so its timing could reveal whether an account exists.
- **Where.** `apps/forest/crates/forest-server/src/grpc.rs`, `apps/forest/crates/forest-server/src/grpc/users.rs`, `apps/forest/crates/forest-server/src/services/users.rs`.
- **Who.** Anyone on the network: online password guessing and credential stuffing at whatever rate they can drive, plus the cheap enumeration the timing difference gives.
- **Fix.** Add per-IP and per-account in-process admission for the auth RPCs with backoff on repeated failures, and hash a dummy password for unknown accounts.
- **Legitimate users.** No, below the limits; a legitimate user only meets backoff after repeated failures.

### SEC-15 — PAT scopes are stored but never enforced

- **What.** Creating a personal access token accepts scopes, stores and returns them, but the resolved actor carries none and no handler consults them: a token created as read-only has the user's full authority.
- **Where.** `apps/forest/crates/forest-server/src/grpc/users.rs`, `apps/forest/crates/forest-server/src/grpc/auth_layer.rs`, `apps/forest/crates/forest-infrastructure/src/runtime/authorize.rs`.
- **Who.** Anyone holding a scoped token — the operator's stated restriction is not honoured, so a read-only CI token can mint non-expiring tokens, link identities or change the password.
- **Fix.** Carry the scopes on the actor and check them wherever a client token's scopes are checked, or reject non-empty scopes until they are enforced.
- **Legitimate users.** Yes, if scopes start being enforced: a token that was relied on beyond its declared scopes stops working.

### SEC-16 — `components:publish` covers the whole `RegistryService` prefix

- **What.** The client-token scope table grants `components:publish` the whole `RegistryService` path prefix, and a trailing-slash scope is matched as a prefix. A token minted to publish from CI therefore also reaches every other registry method of its organisation, including reads of private files and binaries and the destructive unpublish.
- **Where.** `apps/forest/crates/forest-server/src/grpc/auth_layer.rs`.
- **Who.** Anyone holding a leaked or over-shared publish token: they can read private component contents and unpublish versions.
- **Fix.** Enumerate the publish methods exactly, as the read scopes already do, and keep unpublish and the read methods out of the publish grant.
- **Legitimate users.** Yes, if a CI token has been used for reads or unpublish outside publishing; those uses need the right scope instead.

### SEC-17 — Forage webhook URLs are SSRF-able and responses are echoed

- **What.** The webhook URL check accepts any secure URL and additionally allows a loopback host, is a string prefix test rather than a parsed URL, and does not consider where the name resolves. The dispatcher follows redirects and stores non-success response bodies, which the integration page then shows back.
- **Where.** `apps/forage/crates/forage-core/src/integrations/mod.rs`, `apps/forage/crates/forage-server/src/notification_worker.rs`.
- **Who.** An organisation admin of their own organisation (which anyone can create) points a webhook at an internal address and reads the response through the delivery history.
- **Fix.** Parse the URL, require a scheme and host of the expected kind, refuse loopback, private and link-local addresses after resolution, disable redirects, and cap or drop response bodies.
- **Legitimate users.** Yes, narrowly: a webhook that resolves to a private address stops working, which is the intent.

### SEC-18 — Forage directory lookup resolves users in any tenant

- **What.** The directory lookup route accepts any client-credentials token carrying the directory-read scope, then resolves the queried user with forage's own service account and no organisation restriction. The response could include the user id, username, addresses and linked chat identities of a user in any tenant. It was confirmed that no personal data leaked.
- **Where.** `apps/forage/crates/forage-server/src/routes/directory.rs`, `apps/forest/crates/forest-server/src/services/oauth_apps.rs`.
- **Who.** Any user: they create an organisation, register an OAuth app with the directory-read scope and client credentials, and query any address in any tenant.
- **Fix.** Restrict the scope to allowlisted first-party applications, or filter results to users sharing an organisation with the token's organisation.
- **Legitimate users.** Yes, if the scope is restricted: a third-party app that resolved a whole tenant's directory must instead resolve only shared users.

### SEC-19 — The OCI registry serves private components unauthenticated

- **What.** The HTTP server mounts the OCI registry routes with no authentication, and publishing writes every version's CUE files to a path under the registry. Nothing consults component visibility, so anyone who knows an organisation and component name reads a private component's published CUE, including by digest when the version is known.
- **Where.** `apps/forest/crates/forest-server/src/oci_registry.rs`, `apps/forest/crates/forest-server/src/servehttp.rs`, `apps/forest/crates/forest-infrastructure/src/ports/cue_oci.rs`, `apps/forest/crates/forest-features/src/commands/commit_component_upload/mod.rs`. The gRPC reads do check visibility.
- **Who.** Anyone who can reach the registry host and knows the component's name.
- **Fix.** Serve manifests only for public components, or put the registry behind the same bearer and visibility check as the gRPC reads.
- **Legitimate users.** Yes: consumers of public components are unaffected; a private-component consumer needs the same credentials it already uses for the API.

### SEC-20 — Members can reveal admin-set destination credentials

- **What.** Sensitive destination metadata values that are not secret references are withheld from listings, but the reveal RPC returns them and requires only membership. The admin check that guards writing such a value is therefore not mirrored on reading it.
- **Where.** `apps/forest/crates/forest-features/src/queries/reveal_destination_metadata/grpc.rs`, `apps/forest/crates/forest-domain/src/destinations/mod.rs`, `apps/forest/crates/forest-persistence/src/repositories/destinations/mod.rs`.
- **Who.** Any organisation member, on a destination where an admin stored a literal credential. It is mostly moot for rows that use secret references, which is why the reporting audit called it medium; COMBINED raises it toward high where admins store literal credentials, because a member then reads a working credential with one call.
- **Fix.** Require the same role to reveal a value as to write it, or refuse to reveal any sensitive value that is not a secret reference.
- **Legitimate users.** Yes, narrowly: members can no longer reveal a literal credential, which the admin-only write check already implies.

### SEC-21 — Artifact staging is capability-only

- **What.** Uploading and committing an artifact do no authorisation beyond requiring that some token was presented — the handlers never look at the actor, and the commit handler does not call the authorizer at all. The staging id is `Uuid::new_v4()`, so the random id is the whole capability; the creating actor is recorded but never compared.
- **Where.** `apps/forest/crates/forest-features/src/commands/upload_artifact/grpc.rs`, `apps/forest/crates/forest-features/src/commands/commit_artifact/grpc.rs`, `apps/forest/crates/forest-features/src/commands/begin_upload_artifact/mod.rs`, `apps/forest/crates/forest-server/tests/accepttest/authz_coverage.rs`.
- **Who.** Anyone who learns a staging id — from logs, a shared CI workspace or a leaked request — can add files to another user's artifact and commit it as that user. With SEC-03 it also decides the file names a release writes.
- **Fix.** Record the uploader and require the same actor, or an admin, to upload and commit, and mark the staged artifact read-only once committed.
- **Legitimate users.** Yes: a pipeline must present the same identity for begin, upload and commit, which it normally does.

### SEC-22 — Page sizes and upload sizes are unbounded

- **What.** The shared pagination helper copies the requested page size straight into the query limit and accepts any offset, and the notification and user listings do the same; only component search clamps. Separately, the component binary upload buffers each stream in memory with no size or concurrency cap, and artifact upload bounds neither file count nor total size.
- **Where.** `apps/forest/crates/forest-grpc-mapping/src/organisations.rs`, `apps/forest/crates/forest-features/src/queries/list_notifications/grpc.rs`, `apps/forest/crates/forest-server/src/grpc/users.rs`, `apps/forest/crates/forest-features/src/commands/upload_component_binary/grpc.rs`, `apps/forest/crates/forest-features/src/commands/upload_artifact/mod.rs`.
- **Who.** Any authenticated user: a maximum-sized page repeated makes the server materialise a table per call, and a large binary upload buffers hundreds of megabytes per request in the server's memory.
- **Fix.** Clamp the page size and reject offsets past the total, and cap upload size, file count and concurrent uploads.
- **Legitimate users.** No, below the caps.

### SEC-23 — Server-stream tasks outlive their clients

- **What.** The notification stream loops forever, polling the database on an interval, and exits only when a send fails; a client that disconnects while nothing matches leaves the task polling. The event subscriptions and the release-wait streams follow the same shape.
- **Where.** `apps/forest/crates/forest-server/src/grpc/notifications.rs`, `apps/forest/crates/forest-features/src/queries/subscribe_events/mod.rs`, `apps/forest/crates/forest-server/src/grpc/release.rs`.
- **Who.** Any logged-in user: repeatedly opening and dropping streams for a project with no matching events accumulates polling tasks and can exhaust the database pool.
- **Fix.** Stop the loop when the response channel closes, cap concurrent streams per user, and give a stream a maximum lifetime.
- **Legitimate users.** No: a live client keeps its stream as before.

### SEC-24 — Avatar upload decodes unbounded images

- **What.** The profile-picture upload decodes the submitted image, resizes and re-encodes it inline on the async runtime, with no limit on pixel count. A small file can therefore decode to a very large bitmap, and decoding on the runtime threads also stalls other requests.
- **Where.** `apps/forage/crates/forage-server/src/routes/auth.rs`.
- **Who.** Any signed-in user, a few times concurrently.
- **Fix.** Read the dimensions from the header, set decoder limits, and decode in a blocking task behind a concurrency limit.
- **Legitimate users.** No: ordinary avatars are far below any sensible pixel cap.

### SEC-25 — The org private SSH key is loaded into jobs that run PR code

- **What.** The organisation's private SSH key is loaded into an ssh-agent for the test jobs, which compile and run the pull request's own build scripts, npm scripts and procedural macros; only the image build job carries the same-repository guard.
- **Where.** `.github/workflows/ci.yaml`.
- **Who.** A collaborator, or someone using a stolen collaborator account, opens a pull request whose build reads the agent socket and uses the key; fork pull requests receive no secrets.
- **Fix.** Add the same-repository condition to the test jobs, or remove the ssh-agent from them.
- **Legitimate users.** Yes, only if a test job genuinely needs the key to fetch private modules; those jobs then need the guard instead.

### SEC-26 — Flux `reconcile_url` is POSTed with no allowlist

- **What.** The flux reconcile URL comes from member-writable destination metadata and is POSTed by the runner or server with no scheme or host restriction, following redirects. The failure reason is written to the release log the release author can read, so it is a blind probe of internal endpoints.
- **Where.** `apps/forest/crates/forest-runner/src/destinations/fluxv1.rs`, `apps/forest/crates/forest-server/src/destinations/fluxv1.rs`.
- **Who.** Any organisation member who can write destination metadata.
- **Fix.** Require a secure URL and refuse loopback, private and link-local addresses after resolution, and stop following redirects.
- **Legitimate users.** Yes, narrowly: a reconcile endpoint resolving to a private address stops working.

### SEC-27 — `authz_coverage` accepts marker strings that no longer exist

- **What.** The authorization-coverage test's handler scan accepts several marker strings that appear nowhere in the tree, so that half of the guardrail reduces to matching a generic path or an allowlist entry. A body containing one of the dead strings in a comment passes without any check, which is exactly how SEC-06's omission stays invisible to CI.
- **Where.** `apps/forest/crates/forest-server/tests/accepttest/authz_coverage.rs`.
- **Who.** No attacker path: it is a guardrail-quality defect that weakens a test's promise rather than the running server.
- **Fix.** Drop the dead markers and make the feature-entry scan assert a role check rather than any `require_` prefix.
- **Legitimate users.** No: it is a test change, and it makes the test stricter.

### SEC-28 — Workflow-level `packages: write` is inherited by PR jobs

- **What.** The CI workflow grants package write permission at the workflow level, and the test, docs and provider jobs never override it, so the third-party actions they run hold that grant.
- **Where.** `.github/workflows/ci.yaml`.
- **Who.** A compromised or malicious third-party action in a job that runs on a pull request could publish or overwrite packages.
- **Fix.** Set contents-read per job and grant package write only to the image-build job.
- **Legitimate users.** No: the build job keeps the permission it needs.

### SEC-29 — Two RSA private keys are committed as test fixtures

- **What.** Two RSA private keys are committed: one a PEM key file, one an inline key string in a Rust source file. They are test material, but a committed key is a reusable credential wherever it is accepted.
- **Where.** `apps/forest/crates/forest-infrastructure/src/ports/terraform/github_modules/test_key.pem` (PEM RSA private key), `apps/forage/crates/forage-server/src/test_providers.rs` (inline RSA private key).
- **Who.** Anyone with repository read access; the risk is whatever accepts the key outside the tests.
- **Fix.** Generate the keys in the tests instead of committing them, and rotate either one that has ever been trusted.
- **Legitimate users.** No: the tests keep working with generated keys.

### SEC-30 — Third-party Actions are pinned to mutable tags where they hold deploy secrets

- **What.** Third-party actions in the build, release and deploy workflows are pinned to mutable major version tags, in jobs that hold write and deploy secrets.
- **Where.** `.github/workflows/ci.yaml`, `.github/workflows/release-please.yml`, `.github/workflows/deploy-ecs.yml`.
- **Who.** Whoever can retag or compromise the upstream action inherits the job's secrets.
- **Fix.** Pin each action to a commit digest and let the dependency updater keep it current.
- **Legitimate users.** No.

### SEC-31 — Forage's auxiliary cookies lack `Secure`

- **What.** Only the main session cookie is built with the secure flag; the MFA-session, OAuth-state and OAuth-link cookies are hand-written headers with `HttpOnly` and `SameSite` but no `Secure`. These cookies carry CSRF and MFA state, so interception weakens those flows rather than handing over a session.
- **Where.** `apps/forage/crates/forage-server/src/auth.rs`, `apps/forage/crates/forage-server/src/routes/auth.rs`.
- **Who.** Anyone able to inject a plaintext request to the host, so the browser sends those cookies unencrypted.
- **Fix.** Add the secure flag to every hand-written cookie, or build them with the cookie builder.
- **Legitimate users.** No, over HTTPS.

### SEC-32 — Token secrets have no length floor

- **What.** The access-token and refresh-token secrets are read from configuration with no minimum length or entropy check and used directly as signing keys, so a short operator value yields a guessable key.
- **Where.** `apps/forest/crates/forest-server/src/cli.rs`, `apps/forest/crates/forest-server/src/tokens.rs`.
- **Who.** An operator who deploys a short or default secret, and then anyone who can guess the key.
- **Fix.** Require at least 32 bytes at startup and refuse a default or empty value.
- **Legitimate users.** Yes, only for a deployment whose secret is too short: it fails at startup instead of running insecurely.

### SEC-33 — `tofu` is owned by the runtime user

- **What.** The image hands the OpenTofu binary to the runtime user, so after any code execution in that process (SEC-01, SEC-03, SEC-02) the attacker can replace the binary, and every later tenant run executes their version with that tenant's resolved credentials.
- **Where.** `apps/forest/Dockerfile`.
- **Who.** Whoever achieves code execution in the runtime process first; the payoff is persistence across tenants.
- **Fix.** Keep the binary owned by root with mode 0755.
- **Legitimate users.** No.

### SEC-34 — Login, sign-up and magic-link forms have no CSRF token

- **What.** State-changing forms carry and check a CSRF token except the login, sign-up and magic-link posts, which do not. A third-party page can therefore drive those posts with the victim's browser.
- **Where.** `apps/forage/crates/forage-server/src/routes/auth.rs`.
- **Who.** An attacker who persuades a signed-in user to load their page: login CSRF, making the browser sign in as the attacker.
- **Fix.** Issue and check a CSRF token on those forms too, or bind them to an origin check.
- **Legitimate users.** No.

### SEC-35 — The enforced CSP has no `script-src`

- **What.** The report-only policy carries a `script-src` directive, but the policy the server actually enforces does not, so scripts are not restricted by the enforced policy.
- **Where.** `apps/forage/crates/forage-server/src/security_headers.rs`.
- **Who.** Anyone who lands script injection into a page; the enforced policy gives no `script-src` backstop.
- **Fix.** Add the `script-src` directive the report-only policy already has to the enforced policy.
- **Legitimate users.** No, if the enforced policy matches the report-only one that has been running.

### SEC-36 — `/avatars/{identifier}` redirects to a user-set URL

- **What.** The avatar route redirects to the profile picture URL stored on the account, which a user sets to any value, so the route becomes an open redirect.
- **Where.** `apps/forage/crates/forage-server/src/routes/auth.rs`.
- **Who.** Any user, by setting their own profile picture URL; whoever follows a link to their avatar is redirected off-site.
- **Fix.** Allow only an expected scheme and host, or serve the image instead of redirecting to a user-controlled URL.
- **Legitimate users.** Yes, narrowly: a profile picture URL outside the allowed hosts stops redirecting.

### SEC-37 — A now-empty forage role list leaves the cached roles in place

- **What.** forage caches the organisation list from the identity provider, and the cache is not cleared when the fresh list comes back empty, so a removed admin keeps forage-only admin access — integrations, webhooks — until the next token refresh.
- **Where.** `apps/forage/crates/forage-server/src/auth.rs`.
- **Who.** A user removed from an organisation continues to act as its admin in forage for that window.
- **Fix.** Treat an empty fresh list as a real answer and clear the cache.
- **Legitimate users.** Yes, only in the narrow case of a user who is genuinely in no organisation; a user who is in one keeps the access they have.

### SEC-38 — Members can disable admin-created apps; nothing guards the last admin

- **What.** Deleting, suspending and revoking an app's tokens are member-level, so a member can disable an app an admin created, and removing a member or changing a role has no guard against leaving an organisation with no admin.
- **Where.** `apps/forest/crates/forest-features/src/commands/delete_app/grpc.rs`, `apps/forest/crates/forest-features/src/commands/suspend_app/grpc.rs`, `apps/forest/crates/forest-features/src/commands/revoke_app_token/grpc.rs`, `apps/forest/crates/forest-features/src/commands/remove_member/grpc.rs`, `apps/forest/crates/forest-features/src/commands/update_member_role/grpc.rs`.
- **Who.** Any organisation member (for app sabotage) or any org admin (for the last-admin case).
- **Fix.** Require admin to change an app's state or tokens, and refuse a member change that would remove the organisation's last admin.
- **Legitimate users.** Yes, if a non-admin relied on managing apps; that is the intent of the change.

### SEC-39 — `CreateDestination` skips the GitHub-modules admin check

- **What.** Updating a destination enforces the GitHub-source and GitHub-modules admin check that creating one does not, so the same destination can be created without it. The reporting review marked this as suspected rather than confirmed.
- **Where.** `apps/forest/crates/forest-features/src/commands/create_destination/grpc.rs`, `apps/forest/crates/forest-features/src/commands/update_destination/mod.rs`.
- **Who.** Any organisation member who creates a destination rather than updating one.
- **Fix.** Apply the same check on create.
- **Legitimate users.** Only if a non-admin was relying on creating such a destination.

### SEC-40 — The flux webhook signature is replayable

- **What.** The flux webhook's HMAC covers only the body, with no timestamp or nonce, so a captured request can be replayed.
- **Where.** `apps/forest/crates/forest-server/src/webhooks.rs`.
- **Who.** Anyone who observes a webhook request can resend it.
- **Fix.** Include a timestamp in the signed material and refuse a stale one, or carry a nonce.
- **Legitimate users.** No.

### SEC-41 — User refresh-token rotation is non-atomic with no reuse detection

- **What.** Rotating a user refresh token is not atomic and a reused old token is not detected, unlike the OAuth-app path, which does both.
- **Where.** `apps/forest/crates/forest-server/src/grpc/users.rs`, `apps/forest/crates/forest-server/src/services/users.rs`.
- **Who.** Someone who obtains a refresh token can often use it alongside the legitimate client without detection.
- **Fix.** Rotate in one atomic statement and treat a reused token as a compromise, as the OAuth-app flow does.
- **Legitimate users.** No, unless two clients race the same refresh; that race is what reuse detection is for.

### SEC-42 — User search and `GetUser` could expose other users' profiles

- **What.** The user-search listing could return users from any tenant, with no page cap and no rate limit, and the single-user read could return another user's full profile — addresses, linked providers and MFA status — to any caller who names them. It was confirmed that no personal data leaked. This is the enumeration both audits excluded as already known, now including the profile read.
- **Where.** `apps/forest/crates/forest-server/src/grpc/users.rs`, `apps/forest/crates/forest-server/src/services/oauth_apps.rs`.
- **Who.** Any authenticated user, for any address in any tenant.
- **Fix.** Decided 2026-12-18: fix it the way GitHub does, in #671 (`fix/users-search-authz`). Co-members are searchable by username and email; users outside the caller's organisations by username only, with a search term required and a page cap. Lookups of users outside the caller's organisations are rate-limited per caller. Other users see only the public profile. Service accounts are unchanged. SEC-45 covers what stays open.
- **Legitimate users.** Yes: a caller can no longer find a user outside its organisations by email, list users without a search term, or read another user's full profile; finding co-members, and outsiders by username, still works.

### SEC-43 — Remote-runner log masking misses sensitive raw metadata

- **What.** Remote runners mask secret references and literal forms in release logs, but not sensitive raw metadata values or their encoded variants.
- **Where.** `apps/forest/crates/forest-server/src/scheduler.rs`, `apps/forest/crates/forest-runner/src/logger.rs`.
- **Who.** Anyone who can read a release log, which includes the members of the releasing organisation.
- **Fix.** Mask sensitive metadata by its sensitivity flag rather than by matching reference syntax.
- **Legitimate users.** No: logs lose a value that should not have been there.

### SEC-44 — CLI vendoring can overwrite the consumer's own `*.cue` files

- **What.** The vendoring step writes each file into the destination directory even after the path check has rejected it, so a component publisher can overwrite the consumer's own CUE files, including its root `forest.cue`.
- **Where.** `apps/forest/crates/forest/src/services/components.rs`.
- **Who.** A component publisher whose component a consumer vendors; the consumer's manifest is replaced.
- **Fix.** Skip files the path check rejects instead of writing them anyway.
- **Legitimate users.** No: rejected paths were never meant to be written. See SEC-07 for the object-key collision that makes a vendored overwrite reach across organisations.

### SEC-45 — `GetOrganisations`, and `GetUser` probing, cross tenants

- **What.** The organisation listing could return organisations the caller is not a member of, and the user read answers for an address or provider identity with no organisation in common, so a caller could probe whether an account exists. It was confirmed that no personal data leaked.
- **Where.** `apps/forest/crates/forest-server/src/grpc/release.rs`, `apps/forest/crates/forest-server/src/grpc/users.rs`.
- **Who.** Any authenticated user, for any address in any tenant.
- **Fix.** Require a shared organisation for the read, or restrict it to the platform service account.
- **Legitimate users.** Yes, if a caller listed or probed outside its own organisations; reads inside a shared organisation are unchanged.

## Disputed or unconfirmed

- **`ResolveSecret` org scoping** was reported as a separate high finding and disproved: the service-account key is a single global value, so it already reaches every organisation it is presented for. It is recorded above as SEC-11 at low severity, with the real fix being to split the service identity.
- **`CreateDestination` versus `UpdateDestination`** (SEC-39) was reported as suspected rather than confirmed and has not been re-read for this catalogue.
