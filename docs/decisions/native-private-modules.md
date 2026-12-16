---
type: Decision
title: Fetch private OpenTofu modules with the GitHub App
description: Proposed. A trusted installer fetches approved module commits over HTTPS with a repository-scoped installation token. OpenTofu receives the verified files, not the token.
resource: https://github.com/understory-io/forest/tree/main/apps/forest/crates/forest-infrastructure/src/ports
tags: [terraform, github, modules, secrets]
status: draft
generated: { by: claude-code/openai-codex-gpt-6.3-astra, at: 2026-12-15T13:09:10Z }
sources:
  - id: worker-exception
    title: Kasper's worker decision relayed by tf-restore-orchestrator on 2026-12-15
    resource: urn:understory:tf-restore:forest-pilot:2026-12-15:worker-exception
  - id: installation-token
    title: Generating an installation access token for a GitHub App
    resource: https://docs.github.com/en/apps/creating-github-apps/authenticating-with-a-github-app/generating-an-installation-access-token-for-a-github-app
---

**Keep the module source in the Terraform root. Give only the installer access to GitHub.** The private Data dependency is `understory-io/infrastructure-modules`. A provider lock does not pin module contents. A tag alone can move. A GitHub App installation that can read all repositories is too broad to pass to a project.

## Authority

Reuse the [organisation installation binding](/decisions/pull-request-rollout-annotations.md) held by Forage. The initial App is `understory-forest`, installation `182641193`. Its custodian owns signing. No second App private key, SSH key, runner-wide Git config, deploy credential or token shared with PR checks. A workflow identity can authenticate a request to Forest; it is not itself a GitHub repository read grant.

The organisation operator and module owner approve an exact grant per consumer: immutable organisation, project, environment, destination, root, source repository ID and trusted ref; installation, module repository ID and canonical path; allowed module subdirectory, literal source, ref, full commit and tree digest. Record the grant revision. Start with separate Data grants for `data-dev@data-dev` and `data@data-prod`. Platform `dev@platform-dev`, `prod@platform-prod` and `finance@finance` get **no** token merely by enrolling. Issue nothing for local or public modules. Core stays outside this rollout.

## One installer, no persistent module cache

`forest-domain` owns the grant rules. `forest-features` coordinates admission, lease and cleanup. `forest-infrastructure` owns one acquisition and materialization adapter; `forest-server` only wires it. Replace the standing Git object mirror proposed in #468 with trusted HTTPS acquisition. Keep its private, read-only per-job view and offline consumption. No cross-job object store, shared writable cache or access by digest alone. Recheck the grant and fence before every materialization and delete the view at job end. Job-local verified files are not credentials and must still remain private.

This changes the proposed private-worker requirement for these five scopes, not the checks on the root, phase or state. The operator engine catalog from #457 and the [committed provider lock](/decisions/terraform-lock-files.md) remain independent prerequisites. Local preparation in #472 never consumes a token; respect its staged file set, including the exclusion of Platform's independent `state-crypto` root.

## Resolve once per reviewed job

1. Forest verifies the admitted source SHA, locked providers, purpose, binding revision, active lease and fence. Reject arbitrary pull request code, a mismatched job, or a request for a repository selected only by the caller. Read the actual root and transitive module declarations, including overrides and JSON. Require static, canonical sources. Reject unreviewed sources before fetching them.
2. The installation owner verifies the current organisation and repository identities. For one allowed private repository request an installation token with exactly that numeric `repository_ids` entry and `permissions: {contents: read}`. Omitting either can inherit broader installation rights.[^installation-token] Require evidence of the selected repository, read-only contents, implicit metadata read only and a valid expiry. Refuse broader or unverifiable results. Never return the App key or JWT to Forest jobs.
3. The trusted worker installer uses the short-lived token only for the approved GitHub HTTPS fetch. It runs **before** root or provider execution, with no AWS, vendor, state or writer authority. Use a fresh private directory and an in-memory credential callback restricted to the exact host and repository. No token in a URL, argument, repository config, environment inherited by child processes, trace, artifact or error. Disable interactive prompts, redirects, alternate transports, hooks, external filters, submodules and inherited credential helpers. Bound bytes, files, recursion and fetch time. Revoke the token after fetching, including on failure. GitHub's one-hour expiry is an upper bound, not a job lease. Stop and alert on uncertain revocation; a lost worker cannot guarantee early revocation.
4. Fetch only the approved ref, peel it to the reviewed commit and verify the source tree digest. Refuse moved tags, repository transfers, symlinks, gitlinks, path escapes, replacement objects or external object stores. Resolve the entire transitive graph the same way, including public registry dependencies pinned to an approved archive digest. A changed graph requires new review. A root without private dependencies never contacts the token service.
5. Close the fetcher and remove its credentials and Git metadata. Supply a job-private verified module tree to the existing native installer. Preserve source strings and module paths. Allow only the reviewed sources to resolve to those local snapshots. Do not rely on a Git URL rewrite alone: OpenTofu can also install registry, archive and other sources. Check the installed graph, paths and digests before running providers. Reject any unplanned fetch or changed module; do not silently try the network. The public Cloudflare registry module is a separate input, not a reason to grant GitHub credentials.
6. Bind the canonical module manifest digest, source, grant revisions and provider lock to the attempt and saved plan. A later authorised apply must use the same verified bytes and a still-valid grant. A moved ref, missing bytes or revoked grant stops it; no implicit upgrade. On cancellation or lease loss, discard work and invalidate access. Audit attempt, repository ID, commit, grant, digest, expiry and result only. Never publish source files or raw command output.

## Installer boundaries

Before any request, require an operator-approved HTTPS origin and exact endpoint for that dependency, including public registry metadata and archive downloads. No caller-chosen discovery, mirror, redirect or archive host. Check the resolved and connected address; refuse private, loopback, link-local and other non-public destinations. Never forward credentials on public requests. With no approved endpoint, stop before fetching. These are installer checks, not a network-wide egress policy.

Limit an attempt to 64 modules, nesting depth 16, 10,000 files, 128 MiB downloaded, 512 MiB expanded and five minutes total. Enforce limits during streaming and extraction. Refuse an incomplete graph. Materialize all modules from approved files before init and disable module retrieval (`init -get=false`); reject any missing installation rather than falling back to discovery. Only then allow providers. Keep state grants, service identity, KMS and Secrets Manager access out of the fetcher, and module credentials out of state grants, events, caches and artifacts.

## Operational choice

**Replacement for the #468 draft, approved for these five destinations on 2026-12-15.**[^worker-exception] Use the normal Linux worker pool, not a dedicated private pool. No network-wide egress filter is required. This is a risk acceptance for reviewed code, not a claim that the current default image is ready. Installer endpoint checks do not constrain provider traffic. A hostile provider may contact reachable internal or metadata endpoints or copy credentials. Do not execute arbitrary PR code.

Keep the process sandbox, private memory-backed workspaces, cleared environment, private home, no inherited descriptors or host credential mounts, and teardown on every exit. Destroy the job volume on worker loss. Run the installer and executor separately: acquisition receives only the scoped fetch grant. After teardown, the executor sees verified read-only files, the pinned engine and provider mirror, the phase reader and a fenced read-only backend, never the fetch grant. Disable ambient provider credential discovery including AWS metadata fallback. This does not block direct network calls. No secrets in destination metadata or `TF_VAR_*`.

**Activation gate:** reconcile #468 with this contract first. Prove on the normal image that the sandbox and private storage work, acquisition cannot inherit state or service credentials, no token survives into init or provider execution, and lost jobs leave no reusable directories. Refuse execution when any required boundary is absent. The existing network and worker requirements of the draft must not simply be switched off on that code.

If the App cannot be used, a **separately approved** per-destination organisation secret may supply a fine-grained, expiring read-only token for the same single repository. Use the existing [secret store](/decisions/secret-use-policies.md) only for the installer, never generic metadata or job environment injection. At `SecretStore::resolve`, require the single exact destination selector and independently verify immutable consumer, grant and purpose. Selectors match by name with OR semantics. Refuse missing or broadened policy, disabled value or changed current version. Record the current version at admission and compare it again at use: the store retains no old value. Rotation invalidates the attempt. Audit use and revoke the old token. Never switch modes on an authentication error. If neither grant is available, stop before taking the state lock.

Reserve the class `forest-module-fetch-` in the same store. Only a trusted installer context derived from an active lease may resolve it. Deny **every** generic destination, integration and field-selection path before decryption, even for the right destination, an empty use policy or a caller claiming installer purpose. Check the policy and active version against the exact value returned in one consistent resolution, not by prechecking metadata and later fetching the latest value. Test generic destination and integration references on the allowed destination, field access, forged purpose, missing policy and rotation during resolution. None may obtain a value.

## Offline option for normal releases

Normal embedded Terraform execution has a separate, opt-in module-only
mirror. It reuses the offline installer with operator-owned pins matched to
the destination UUID, project UUID and environment. It never issues GitHub
credentials or installs the native provider archive. The module pin digest
is checked again against the saved plan before apply. A read-only catalog is
not isolation from Terraform or providers sharing the worker's filesystem;
the mirror is only for a worker trust domain whose jobs may read that source.
This is not the GitHub App fetcher proposed above and does not amend native
parity admission.

## Acceptance before enabling

Prove Data init with its existing tag and subdirectory, a nested module, a public archive and a locked provider. Confirm the job observes the reviewed bytes and no Git credentials. Verify no private fetch for Finance without a private dependency. Exercise wrong destination, transfer, moved tag, excess permission, expiration, ambiguous path, unapproved nested source, redirected archive, cancellation and credential cleanup. Refuse materialization after grant revocation and access by a second project requesting the same digest. No provider execution, plan or state mutation on refusal. This decision does not enable the installer or authorise token issuance.

[^worker-exception]: Kasper approved normal workers without an egress requirement for this wave. Recorded by `tf-restore-orchestrator` in the internal `tf-restore/notes/FOREST-PILOT.md`, 2026-12-15, 13:25 entry and “Resulting scope”, item 4. This approval does not enable execution.
[^installation-token]: GitHub, [Generating an installation access token for a GitHub App](https://docs.github.com/en/apps/creating-github-apps/authenticating-with-a-github-app/generating-an-installation-access-token-for-a-github-app).
