---
type: Decision
title: Forest tests gate the deploy
description: build ok and resolve-images wait on the forest tests job, exactly as they already wait on forage tests, so a red forest test run stops the dev and prod deploy instead of only the merge.
resource: https://github.com/understory-io/forest/blob/main/.github/workflows/ci.yaml
tags: [ci, deploys, testing]
status: stable
generated: { by: omp/deepseek-v4.1-flash, at: 2026-12-12T15:01:24Z }
---

**`build ok` and `resolve-images` now need `forest-tests`, with the same `success|skipped` treatment forage tests already get: a red forest test run fails `build ok` and keeps `resolve-images`, and so every deploy after it, from running.**

## Context

`resolve-images` resolves the images a run built to digests and hands them to `deploy-dev`; `verify-dev` and `deploy-prod` follow it. It needed `changes`, `build-and-push` and `forage-tests`, and nothing else. Forest tests ran in their own job, in parallel, and were not on the deploy path at all — CI could deploy a commit whose forest tests were red. The same was true of the merge gate: `build ok` needs `forage-tests` but not `forest-tests`.

Forage tests got their place on purpose. #346 added `forage-tests` to `build ok` after a review found the job ran but nothing waited on it, and #351 added it to `resolve-images`, because a red forage run could only stop a merge, not a deploy.

## Decision

- **`build ok` needs `forest-tests`** in addition to `forage-tests`, with `success|skipped` passing and anything else failing with a `::error::forest tests reported '<result>'` line. `skipped` stays a pass because the job is path-filtered: a commit that does not touch `apps/forest/**` must not hold a PR or a deploy shut.
- **`resolve-images` needs `forest-tests` and excludes `failure` and `cancelled` from it**, in its `if:` beside the same exclusion for `forage-tests`. `deploy-dev`, `verify-dev` and `deploy-prod` need `resolve-images`, so one gate orders the whole deploy chain after both test jobs.
- **`forest-sqlx` checks both SQLx metadata sets beside `forest-tests`,** against its own migrated Postgres. Both gates require `forest-sqlx` to succeed when Forest is selected. If either check fails, the change cannot merge or deploy; if Forest is not selected, `forest-sqlx` can be skipped.
- **`build-and-push` keeps `needs: changes`.** It still starts in parallel with the tests, so the gate adds no wall-clock time before the build; it only orders the deploy after the tests.

## Consequences

- A failing forest test now blocks a forest-server deploy to dev and prod, which is the point: the forest-features layout work moves large parts of forest-server, and the test suite should stop a bad move before it reaches a cluster.
- `resolve-images` is shared by both apps, so a failing forest test also withholds that commit's Forage deploy. Intended: dev and prod always get the images one run built, and that run's tests have to pass.
- Merges are gated on forest tests too, through `build ok`. Forest tests are no longer "not a required check" in effect; they are part of the required context.
- A ci.yaml change matches the forest and forage path filters, and `terraform_provider`'s, so merging this rebuilds and deploys both apps from unchanged source.
