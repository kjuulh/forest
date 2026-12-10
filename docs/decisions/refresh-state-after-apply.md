---
type: Decision
title: A deploy records refreshed state after each successful apply
description: After each terraform@1 root applies successfully, the same release job plans and applies a refresh-only plan for that root (never one that drops a resource), so the next drift check does not report the release's own computed changes; a failed or interrupted refresh only warns and never fails the deploy.
resource: https://github.com/understory-io/forest/blob/main/apps/forest/crates/forest-server/src/destinations/terraformv1.rs
tags: [terraform, drift, releases, release-jobs]
status: draft
generated: { by: claude-code/claude-opus-5-5, at: 2026-12-04T19:00:00Z }
---

**After a root's apply succeeds, the deploy step runs `plan -refresh-only -out` for that root and applies that plan, in the same job, with the same backend credential, unless the plan would remove something from state. It is best effort: it never fails the deploy.**

## Context

`forest release drift` is a refresh-only plan. An apply can move attributes it did not set. Changing an `aws_iam_role_policy` changes the role's computed `inline_policy`, and state keeps the old value until something refreshes it. So the first drift check after such a release reports the release itself as drift (exit 2). crowdin-sync showed this in dev and prod after its adopting release and again after its 0.2.2 release. ECS task definitions show the same class with `tags = {}`.

The fixes inside the component that were tested on LocalStack all still drift: `ignore_changes`, `aws_iam_role_policies_exclusive` and explicit tags. Two shapes do not drift: the role's deprecated `inline_policy` block, and managed policies. ForestCoreDeploy is explicitly denied from attaching managed policies to Lambda roles. In the same experiment, a refresh-only apply after the deploy made the next check exit 0.

## Decision

- **Where:** in both apply paths of `terraformv1.rs` (the direct `plan -out` + `apply`, and `apply_staged_roots` for an approved plan). It runs per root, right after that root's apply succeeds. A root that fails is never refreshed, so the next check shows a half-applied state instead of recording it quietly.
- **Same job, same plumbing:** it runs through `run_command`, under the job's lease and with its fenced backend credential. An interruption therefore reaches tofu as SIGINT, which releases the state lock.
- **Warn, never fail:** the apply already changed the world. Failing the step would make a retry re-plan an apply that succeeded, and nothing depends on the refresh having run. It is skipped when the step is already interrupted. An error, including an interruption mid-refresh, is logged as a warning in the deploy log and in tracing, and is never retried. If the lease was lost, Complete is refused by the dead fence anyway, and the retry re-plans to an empty plan.
- **Never drops a resource.** Most AWS providers treat NotFound on read as "gone", and retry only during the apply that created the resource. A separate refresh seconds after a create can read an eventually consistent object (IAM) as missing, and `-auto-approve` would then write a state without it. The next release would fail with `EntityAlreadyExists` and need a hand `import`. So the refresh is planned first and shown as JSON. If its `resource_drift` holds any `delete`, nothing is recorded and the log names the addresses. The next drift check shows whether they really are gone. A refresh plan with no changes is not applied, so it adds no state version.
- **Visible:** the deploy log says it ran and how long it took per root (`forest: refresh-only apply for <root> took <s>s`). That shows whether it ever eats into the drain window of a large root.

## Consequences

- Drift right after a release is clean. One extra refresh per root per deploy costs a few seconds for typical roots.
- A hand change made in the seconds between the apply and the refresh is absorbed. Every deploy apply already absorbs hand changes made before it, so a refresh-only drift check sees an out-of-band addition only until the next release, with or without this step. The durable control for extra grants is `*_exclusive` resources in the components.
- Destroy applies are refreshed too. That is harmless, because the state is empty.
