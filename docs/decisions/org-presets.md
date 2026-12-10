---
type: Decision
title: Presets select projects by tag and yield to overrides
description: Shared triggers, pipelines and policies are organisation rule sets chosen by project tags in forest.cue; a project's edit to one of their resources becomes its override, and deleting the override restores the preset.
resource: https://github.com/understory-io/forest/blob/main/apps/forest/crates/forest-server/src/services/org_rules.rs
tags: [presets, rule-sets, pipelines, triggers, policies]
status: draft
generated: { by: claude-code/claude-opus-5-5, at: 2026-12-02T18:00:00Z }
---

**An organisation manages its ways of shipping as presets, organisation rule sets, rather than each project's triggers, pipelines and policies. A project opts in by tagging itself in `forest.cue`, and can still override any part.** Requested by Kasper on 2 December 2026: "if you use certain presets of tags, you automatically get access to shared policies and pipelines etc, but can still override it yourself".

## Context

Understory's prod organisation has 39 triggers, 41 pipelines and 7 policies over 65 projects. 31 of the triggers are the same trigger, and 19 of the pipelines are the same `data-dev` then `data-prod` pipeline. Managing every copy in Terraform repeats that configuration and still misses new projects. Organisation rule sets already materialize resources into projects matching a selector, and skip a name the project already uses. No project carried tags, because `forest.cue` metadata reached Forest only on `forest publish`, and a project couldn't override a materialized resource, because the next reconcile overwrote its edit.

## Decision

- **A preset is an organisation rule set.** Its selector usually names tags. A project matches when it carries all of them.
- **Projects choose by tag.** `forest release annotate` sends `project.metadata` from `forest.cue` before recording the release, so a new tag applies to that release's triggers. Failure to send is a warning, never a failed release.
- **Materialized resources are ordinary project resources** with the preset's names, and are tracked in `organisation_rule_set_materializations`.
- **An edit is an override.** Updating a materialized trigger, pipeline or policy through the API removes its materialization row, so the preset stops updating it. Disabling counts as an edit.
- **Deleting restores.** Deleting a project's trigger, pipeline or policy reconciles the project, so the preset recreates its copy at once. To opt out of one resource, disable it. To leave a preset, drop the tag.
- **Names can be reused.** Trigger and policy aggregates accept a create after a delete, starting a new resource with a new id, which restoring needs.

## Consequences

- `infrastructure-forest` manages environments, destinations and presets, and leaves per-project resources to the exceptions.
- A project tagged into a preset keeps any same-named resources it already has as overrides. Moving it fully onto the preset means deleting those copies, one reviewed change per project.
- Rule sets and materializations are still plain tables written with raw SQL, an exception to /decisions/persistence-mire.md that moving them onto mire would remove.
- The UI doesn't yet show which resources come from a preset.
