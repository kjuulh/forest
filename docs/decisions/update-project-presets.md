---
type: Decision
title: Project updates and preset resources commit together
description: Failed preset planning or materialization leaves project fields, resources, ownership and events unchanged.
resource: https://github.com/understory-io/forest/blob/main/apps/forest/crates/forest-features/src/commands/update_project/mod.rs
tags: [presets, rules, persistence]
status: draft
generated: { by: omp/openai-codex-gpt-6.2-sol, at: 2026-12-15T00:00:00Z }
---

## Context

`UpdateProject` used to save the project before applying [organisation presets](/decisions/org-presets.md). A refusal in a later rule could leave the fields and some preset resources committed even though the RPC failed.

## Decision

**Commit the project and its derived preset configuration in one PostgreSQL transaction.** The `UpdateProject` feature holds the project row lock while it plans against the resulting metadata and applies the plan. If metadata is omitted, the plan uses the metadata visible to the locked update, not a read made before a concurrently committed change. The reconciler also locks the project before reconciling without a field update. The domain owns selectors and validations, persistence owns the SQL, and the feature orchestrates a single command batch.

The batch uses the existing mire transaction to append policy and trigger events and project them inline, alongside project fields, release pipelines and preset ownership rows. Trigger writes still enter through the trigger features. A planning or apply failure aborts the batch. There is no compensating write and no automatic retry.

## Boundaries

- Preset planning or materialization failure returns `Internal` with `reconcile org rule sets for project`. The previous fields (including the update timestamp), resources, ownership and streams remain unchanged. A lost response after a successful commit is not evidence that the update failed.
- Same-name local overrides still win. Runtime destination and environment names remain late-bound. No migration, event shape, stream name or protobuf field changes.
- The transaction does not include subsequent release annotation or a separate organisation rule-set create or edit. Annotation still warns on metadata sync failure and continues with the registered project configuration.
