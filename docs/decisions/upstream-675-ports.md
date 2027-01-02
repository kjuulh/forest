---
type: Decision
title: Upstream #675-line fixes are ported one at a time, not merged
description: Operator decision - upstream Forest's #577, #603 and #446 come onto the fork's trunk as small standalone reviews that meet codebench, without upstream's layer restructure; #577 (Terraform output values hidden) lands first, the Flux audit and the other two are parked.
resource: https://github.com/understory-io/forest/blob/main/apps/forest/crates/forest-server/src/destinations/terraform_output_values.rs
tags: [upstream, terraform, security, codebench]
status: stable
generated: { by: claude-code/claude-opus-5-5, at: 2027-01-02T12:00:00Z }
---

**The full upstream sync (#1302, the #675 line) does not land because it worsens codebench. The operator chose to port three upstream fixes as standalone reviews instead, each meeting codebench and cleaning up what it touches, and not to bring in upstream's layer restructure.**

## Decisions

- **Order:** #577 (security) first, then a read-only check of our Flux code against upstream audit findings SEC-01, SEC-03 and SEC-26 (reported before any fix), then #603, then #446. Each commit credits upstream.
- **#577 lives in forest-server, next to `terraformv1.rs`,** not in `forest-domain` as upstream has it: `destinations/terraform_output_values.rs` (the per-line filter, `hide` for stored plan output, and `log_stdout`, which both of `terraformv1.rs`'s stdout readers now call) and `destinations/terraform_output_lines.rs` (how one line reads). `GetPlanOutput` calls `hide`, and `WaitRelease` maps stored log blocks through `grpc/release_log_lines.rs`, per attempt, so releases recorded before the change and logs pushed by remote runners are hidden on read too. Stored rows are not rewritten. The filter was split into smaller functions to keep complexity under codebench's limit; its behaviour and tests are upstream's.
- **#603 (parked):** a process-wide semaphore in `destinations/terraform_slot.rs`, one call per Terraform run site, sized by `FOREST_TERRAFORM_MAX_CONCURRENT` (default 2).
- **#446 (parked):** pooled sessions get `statement_timeout` 5 min, `lock_timeout` 1 min and `idle_in_transaction_session_timeout` 10 min, set by `DATABASE_STATEMENT_TIMEOUT`, `DATABASE_LOCK_TIMEOUT` and `DATABASE_IDLE_TX_TIMEOUT`. The last name is the operator's and differs from upstream's `DATABASE_IDLE_IN_TRANSACTION_TIMEOUT`. The pool setup moves out of `state.rs` into its own module in the same review.

## Scope cut (2027-01-02)

Because of workstation load, the operator limited this round to #577. The Flux check, #603 and #446 keep the plan above and are not started.
