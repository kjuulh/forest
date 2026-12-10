---
type: Decision
title: service-release checks the image exists, and its default CLI syncs preset tags
description: The reusable service-release workflow takes an optional image-exists reference that it resolves in its registry before releasing, logging in to ECR with inherited access-key secrets; its default forest CLI is v0.3.21, so annotate syncs a project's preset tags.
resource: https://github.com/understory-io/forest/blob/main/.github/workflows/service-release.yml
tags: [ci, releases, lambda, presets]
status: draft
generated: { by: claude-code/claude-opus-5-5, at: 2026-12-04T17:30:00Z }
---

**`service-release.yml` resolves an optional `image-exists` reference before it releases, and installs forest CLI v0.3.21 unless the caller pins another.** The aim is that a Lambda repo (and any other) deploys through this workflow instead of a copied release job.

## Context

Moving the Go Lambda crowdin-sync onto Forest (December 2026), its repo copied an 80-line release job from another service rather than call this workflow. The copy lost `setup-cue` and needed a fix-up PR, pinned forest CLI v0.3.13, and kept only one thing this workflow lacked: a check that the image exists in ECR. `image-tag` rewrites a tag string, so without the check a release can point a function or a service at an image that was never pushed. At least six repos carry such a copy.

The workflow's default CLI was v0.3.8. `forest release annotate` syncs `project.metadata.tags` from v0.3.20, so callers on the default never received the trigger and pipeline a preset gives a project.

## Decision

- **`image-exists`** is a full image reference, empty by default (no check). The workflow resolves it with the `understory-io/workflows` `image-exists` action, pinned by commit.
- **ECR login uses access keys, not OIDC.** An ECR reference logs in to the registry it names (any account the keys may read) with the `AWS_ACCESS_KEY_ID` and `AWS_SECRET_ACCESS_KEY` secrets that `secrets: inherit` already passes. One `run` step holds them, so `forest release prepare` and its components' hooks never see AWS credentials. OIDC would need `id-token: write`, and a reusable workflow that asks for a permission its caller did not grant fails for every caller. Other registries must be readable without logging in.
- **Default CLI v0.3.21**, the newest release. Callers that pin `forest-version` keep their pin.

## Consequences

- Callers track `@stable`, so neither change reaches them until forest moves `stable` past it.
- Unpinned callers move from v0.3.8 to v0.3.21 together. shiitake already releases through this workflow on v0.3.21.
- A private registry other than ECR (for example GHCR) cannot be checked yet; adding it means another login step.
