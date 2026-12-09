---
type: Decision
title: Terraform roots are held to their committed lock file, per destination
description: forest/terraform@1 drops TF_PLUGIN_CACHE_MAY_BREAK_DEPENDENCY_LOCK_FILE, applies with the plan's lock read-only, and adds destination metadata terraform_lock_file - "require" fails a root with no lock or one listing other providers than it uses, "warn" (the default while projects catch up) reports both and resolves as before.
resource: https://github.com/understory-io/forest/blob/main/apps/forest/crates/forest-server/src/destinations/terraformv1.rs
tags: [decision, terraform, providers, supply-chain, security, destinations]
status: draft
generated: { by: claude-code/claude-opus-5-5, at: 2026-12-08T16:30:00Z }
sources:
  - id: hcsec
    title: HashiCorp security advisory HCSEC-2026-64
    resource: https://discuss.hashicorp.com/c/security
  - id: tofu-lock
    title: OpenTofu dependency lock file
    resource: https://opentofu.org/docs/language/files/dependency-lock/
---

# Context

A `forest/terraform@1` run did `init -input=false` with the shared plugin cache and
`TF_PLUGIN_CACHE_MAY_BREAK_DEPENDENCY_LOCK_FILE=true`. A root without a committed
`.terraform.lock.hcl` installed the newest provider its constraints allowed at plan time, and the
cache flag let a cached package in without its hash being in any lock[^tofu-lock]. When HashiCorp
reported unauthorised activity in its release CI[^hcsec], `hashicorp/aws` 6.75.0, published inside
the reported window, had been in 53+ production applies through Forest within days, with nobody
choosing it.

Release logs from 2026-11-25 to 2026-12-08 cover 16 projects with terraform@1 releases:

| State of the lock file | Projects |
|---|---|
| None committed | understory-agent, agent-gateway, cdp-gateway, canopy-data-ui, shiitake, crowdin-sync, whatsapp-agent, screen, canopy-models, canopy-github-ingest, infrastructure-forest (11) |
| Committed, and init changed it (may only add hashes) | infrastructure-dash0, infrastructure-hetzner, infrastructure-ory, infrastructure-tailscale (4) |
| Committed and unchanged by init | infrastructure-metabase (1) |

The first seven get their Terraform from the forest-modules components, which now commit a lock.
OpenTofu logs that it changed a lock both when it adds hashes, which `-lockfile=readonly` allows,
and when it rewrites a `registry.terraform.io` entry from a `terraform`-written lock, which it
refuses. Which of the four needs regenerating is checked with `tofu init -lockfile=readonly` on
each root before its destination moves to `require`. infrastructure-forest uses the
forest provider bundled in the server image, which the docs say not to lock because each build
ships its own binary.

Enforcing a read-only lock everywhere at once would fail at least 11 of 16 projects' next release.

# Decision

- **The cache flag goes.** A cached provider is used only when the lock already lists its hash;
  otherwise `init` downloads and verifies it.
- **When an approved plan saved a lock, deploy restores it and runs `init -lockfile=readonly`**
  under either setting. It does not resolve a different set of providers on behalf of the release.
  An older plan without a saved lock still uses plain `init`.
- **Destination metadata `terraform_lock_file`** sets how plans, prepare, re-plans and drift checks
  treat a root's committed lock:
  - `require`: no lock file fails the release before Terraform runs; a lock listing other providers
    than the root uses fails `init -lockfile=readonly`, with a message saying how to regenerate it.
  - `warn`, or unset: a missing lock is reported in the release log; a committed one is tried with
    `-lockfile=readonly` first, and if it lists other providers the log says so and a plain `init`
    runs, as before.
  - Any other init failure (registry or backend outage, wrong hashes, a locked version outside the
    constraints) fails under either setting, without advice to regenerate the lock: a checksum
    error means the package changed, which is the case to investigate, not to re-lock.
  - Anything else fails the release, so a typo does not silently mean `warn`.
- **Rollout, dev first:**
  1. Merge forest-modules (aws pinned to 6.75.0, lock committed) and let projects pick up the new
     component versions, which Renovate proposes.
  2. Set `require` on dev destinations whose projects all release cleanly, as the release logs show
     (no warning lines), then the matching prod destinations.
  3. Check the four roots whose locks changed with read-only init. Where OpenTofu repeatedly
     rewrites an explicit HashiCorp provider address, fix the source before regenerating its lock.
  4. When every destination but those serving infrastructure-forest is on `require`, make
     `require` the default in a follow-up change and record it here.

# Considered

- **Enforce at once.** Fails at least 11 of 16 projects; rejected.
- **A per-project flag.** Projects have no settings forest-server reads at release time, and the
  risk sits with the destination: its credentials are what a provider runs with. Destinations are
  where the policy belongs.
- **Generate locks server-side.** Forest would choose the versions, which is the problem.

# Provider mirror (proposed, not built)

`FOREST_TERRAFORM_PROVIDER_MIRROR_URL` already points `init` at a network mirror. A mirror filled
only by a reviewed job (for example `tofu providers mirror` from the locked roots into S3 in
platform-prod, served internally) would keep a compromised registry or release out of the path
entirely and survive registry outages. It is not needed for the lock files to work, and adds a
service to run; propose it separately if wanted.

# Consequences

- `warn` lets planning proceed after a lock mismatch. Deploy still fails if read-only init rejects
  the saved lock. Observed 2026-12-09: `infrastructure-dash0` release
  `comfortingly-worthy-groundhog` planned but failed at `deploy-prod` because OpenTofu repeatedly
  rewrote the explicit `registry.terraform.io/hashicorp/aws` address.
  [Dash0 #88](https://github.com/understory-io/infrastructure-dash0/pull/88) changes the source to
  `hashicorp/aws`, regenerates the lock, and records successful read-only init with OpenTofu
  1.12.6. Pending plans still carry their original artifact; release the corrected revision for a
  fresh plan.
- A lock-less root logs a warning on every plan and drift check until it commits a lock.
- Roots without a lock may install a little slower: a provider not in the cache, or in it without a
  locked hash, is downloaded per run.
- Known gap: the re-plan that checks an apply interrupted after it started runs after the
  interrupted attempt's saved plans (and their locks) are deleted, so it uses the committed lock,
  or on a lock-less `warn` root the newest providers. Under `require` the committed lock covers it.
  Keeping the lock when the plan is deleted would close it for `warn` roots.
- Under `require`, a provider upgrade is a reviewed change to the project's pin and lock (or to the
  component it uses); see the guide "Lock Terraform providers".
