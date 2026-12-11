---
type: Decision
title: Release commands act on a selected attempt
description: A slug lists release attempts; approval and rejection use a full intent UUID or an explicit selection on a terminal.
resource: https://github.com/understory-io/forest/blob/main/apps/forest/crates/forest/src/cli/release/show.rs
tags: [releases, approvals, cli]
status: stable
generated: { by: omp/openai-codex-gpt-6.2-sol, at: 2026-12-11T00:00:00Z }
---

Several attempts can share a slug. Picking the newest can approve or reject
an attempt other than the one the operator reviewed. `show` lists attempts by
slug, newest first; exact detail and its approval hint name the full UUID.

Approve and reject either take that UUID or ask the operator to choose an
attempt. After selection they load the exact authoritative intent to resolve
the stage. The existing command RPC and its stage preconditions do not change.

On servers without [exact release intent reads](/decisions/exact-release-intent-reads.md),
the CLI retains the legacy read RPC. The old organisation-wide history can
miss an older UUID and cannot establish prefix uniqueness when capped. A
project scope resolves both limitations on the older server. No other error
triggers the legacy read.

Deploy the exact read service before updating scoped OAuth clients. Older
servers check the token scope before checking whether the method exists and
return permission denied. Falling back on denial would conceal authorization
failures, so those clients keep the previous CLI until the server is updated.
