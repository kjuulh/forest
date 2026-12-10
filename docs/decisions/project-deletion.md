---
type: Decision
title: Deleting a project is refused while it holds Terraform state, and otherwise archives it
description: Proposed. A DeleteProject RPC (org admin) refuses while the project has an active release or any non-empty Terraform state, and otherwise archives the project through a mire event projected onto projects.deleted_at; its triggers, pipelines and policies stop, history stays readable, and the name is not reused.
resource: https://github.com/understory-io/forest/blob/main/apps/forest/crates/forest-server/src/grpc/release.rs
tags: [projects, api, terraform]
status: draft
generated: { by: claude-code/claude-opus-5-5, at: 2026-12-04T16:26:38Z }
---

**Proposed: `forest project delete` calls a new `DeleteProject` RPC (org admin). It refuses while the project has an active release intent or any Terraform state that still lists resources. Otherwise it archives: the project is marked deleted by a mire event and its triggers, pipelines and policies stop matching. Releases, logs and state versions stay readable for audit. The name stays taken.**

## Context

There is no way to delete a project. The September copy of crowdin-sync was torn down with a destroy release, then left behind as a project with triggers. The server has `CreateProject`, `GetProject` and `UpdateProject`, and no delete. Project data is keyed two ways. By `project_id`: `annotations`, `release_intents`, `release_states`, `release_pipelines`, `triggers`, `policies`, `release_tokens`, `organisation_rule_set_materializations`. By organisation and project *name*: `integration_events`, `notifications`, `org_events`, `release_health_observations`, `release_signals`. Terraform state bindings and mire streams come on top. A hard cascade would lose release history and could orphan state that still describes live cloud resources.

## Proposal

- **Refusals.** An active intent. Any `terraform@1` state of the project whose latest version lists resources: run a destroy release first, so Forest never forgets resources it manages. A project with preset tags is refused until they are removed from `forest.cue` or the project is retagged, otherwise a preset would keep materialising resources.
- **Archive, not cascade.** A `ProjectDeleted` event on a new `forest-project` mire stream. Its projection sets `projects.deleted_at` in the same transaction (the `TransactionScope` write path). The SQL readers that matter filter on it: project lists, the trigger matcher, the intent coordinator and preset materialisation. `release annotate` to it fails with "project deleted".
- **The name is not reused.** `projects` has a unique index on (organisation, project), and five tables key history by name. A new project under an archived name would inherit the old one's events, notifications, health and signals. Making names reusable would need a partial unique index over non-deleted rows and moving those five tables to `project_id`, which is a separate decision. Until then `CreateProject` on an archived name fails with "archived; choose another name".
- **CLI.** `forest project delete -o <org> -p <project>` asks for the project name as confirmation, and needs `--yes` without a TTY.
- **Not in scope.** Purging data, which would be a separate admin operation with its own retention decision.

## Size

One server PR: proto, the RPC with an authz check and an acceptance test in `authz_flow.rs`, the stream, a migration adding `projects.deleted_at`, the projection, and the `deleted_at` filter in the readers above. Then one CLI PR. It touches the trigger and coordinator paths, so agree timing with the release-runners work.
