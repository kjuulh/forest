---
type: Decision
title: Documentation structure
description: Decisions and how forest works live in the OKF bundle in docs/; user documentation lives in the docs site, one Diataxis type per directory, checked in CI.
resource: https://github.com/understory-io/forest/blob/main/apps/forest/docs/mkdocs.yml
tags: [docs, diataxis, okf]
status: stable
generated: { by: claude-code/claude-opus-5-5, at: 2026-12-02T20:30:00Z }
---

Kasper, 2 December 2026: "it is not just okf we should implement also diataxis. which also needs a skill etc".

## Decision

- **Two homes, two readers.** The OKF bundle in `docs/` holds decisions and how forest and forage work, for maintainers and agents. The docs site in `apps/forest/docs/docs/` holds user documentation.
- **The site follows Diataxis.** Each top-level directory holds one type: `getting-started/` tutorials, `guides/` how-to guides, `reference/` reference, `concepts/` and `architecture/` explanation. AGENTS.md has the table.
- **Both formats have a skill.** `.claude/skills/okf` and `.claude/skills/diataxis` teach agents to write each; AGENTS.md holds this repo's rules on top.
- **Structure is checked; types are reviewed.** `mise run docs:check` validates the bundle and checks that every site page sits in a typed directory, its section index and the mkdocs nav. CI runs it as `docs structure`, gated by `build ok`. Whether a page's content fits its type is a review question.

## Considered

- **One tree for both.** Rejected: the bundle's frontmatter and bundle-absolute links don't suit mkdocs, and the readers differ.
- **Checking types by heuristics** (titles, imperative verbs). Rejected for now: noisy, and a wrong verdict teaches agents to game the check.

## Consequences

- Some existing pages still mix types: `guides/cue-configuration.md` is mostly explanation and reference, `guides/ci-cd.md` carries explanation sections, and `architecture/mire-migration.md` mixes a decision, a runbook and a status log. Split them when next edited.
- A new page fails CI until it is linked from its index and the nav.
