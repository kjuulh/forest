---
name: okf-open-knowledge-format
description: >
  Read, write and check forest's knowledge bundle in docs/ (repository root), an Open
  Knowledge Format (OKF) v0.2 bundle of decisions and how forest and forage work. Use before adding, changing or reviewing any doc in docs/, recording
  a decision or a glossary term, or when the user mentions OKF, the bundle, frontmatter,
  provenance, `generated`/`verified` or docs:check.
metadata:
  upstream: https://github.com/fabricioctelles/skills/tree/875f4993cf68323d035ba3dbcde91b9efdc6b959/skills/okf-open-knowledge-format
  license: Apache-2.0
---

# Open Knowledge Format (OKF) v0.2

OKF represents knowledge as a directory of markdown files with YAML frontmatter.
forest's root `docs/` is one such bundle. (The user documentation site is `apps/forest/docs/`, which is not part of it.) This skill is the generic format; the service's own
rules on top of it (allowed types, required keys, who sets `verified`) are in
[AGENTS.md](../../../AGENTS.md), "Knowledge bundle", and win where the two differ.

The full spec is [references/spec-v02.md](references/spec-v02.md). §10 (Attested
Computations), §13 and Appendix A (v0.1) don't apply to this bundle.

## Terms

| Term | Meaning |
|---|---|
| **Bundle** | A directory tree of `.md` files; here `docs/`. |
| **Concept** | One file, one unit of knowledge. Its ID is its path minus `.md`: `decisions/integration-events`. |
| **Frontmatter** | The YAML block between `---` lines at the top of a concept. |
| **Source** | Material a concept derives from, listed in `sources`. |
| **Actor** | Who did something: `<producer>/<version>` for agents, `human:<id>` for people, `process:<id>` for automation. |

## Frontmatter

| Field | What it holds |
|---|---|
| `type` | Kind of concept. The only field OKF requires. |
| `title` | Display name. |
| `description` | One sentence; also the concept's line in `index.md`. |
| `resource` | URI of the thing the concept describes. |
| `tags` | YAML list for cross-cutting grouping. |
| `generated` | `{ by: <actor>, at: <ISO 8601> }`: who wrote the content, and when. |
| `verified` | `{ by: <actor>, at: <ISO 8601> }`, or a list of them: who confirmed it. |
| `status` | `draft`, `stable` (default) or `deprecated`. |
| `stale_after` | ISO 8601 instant after which the content is stale. |
| `sources` | List of `{ id, title, resource, author?, last_modified? }`; `resource` is required. |

Unknown keys are allowed; keep any you find.

**Trust tiers** come from `verified`: none is *unverified*, only non-`human:` actors is
*machine-confirmed*, any `human:` actor is *human-reviewed*. Only set `verified` for a review
that actually happened.

## Writing a concept

```markdown
---
type: Flow
title: Deployment event delivery
description: A Terraform rollout becomes one integration event that each matching org event sink delivers at least once.
resource: https://github.com/understory-io/forest/tree/main/apps/forest/crates/forest-server/src/services/integration_events.rs
tags: [flow, integration-events]
status: draft
generated: { by: claude-code/claude-opus-5-5, at: 2026-10-29T09:00:00Z }
sources:
  - id: dash0-deployment
    title: Dash0 deployment event conventions
    resource: https://www.dash0.com/docs/dash0/opentelemetry/semconvs/events/deployment
---

The event is written in the transaction that commits the release outcome, as decided in
[Integration events](/decisions/integration-events.md). Dash0 expects one event per completed
deployment[^dash0-deployment].

[^dash0-deployment]: Dash0 deployment event conventions, "Emission guidance"
```

- **Links** are plain markdown links. Use bundle-absolute paths (`/decisions/integration-events.md`) so they
  survive moves. Say what the relationship is in the surrounding prose; don't add a "Links"
  section.
- **Provenance**: list each outside source once in `sources`, and mark the claim it backs with a
  footnote named by its `id`.
- **Body**: plain markdown. Conventional headings like `# Schema` and `# Examples` are
  optional.

## Reserved files

- **`index.md`** in a directory lists its concepts and subdirectories, one line each:
  `* [Title](file.md) - description`. No frontmatter, except the bundle root's, which may
  declare `okf_version: "0.2"`.
- **`log.md`** is an optional change history. forest keeps none; git and the pull request keep the history.

## Checking the bundle

Run `mise run docs:check` from the repository root. It runs [scripts/validate.sh](scripts/validate.sh)
for OKF conformance.

OKF conformance is three rules: every concept has parseable frontmatter, every frontmatter has
a non-empty `type`, and `index.md` (and `log.md`, where a bundle keeps one) follow their
structure.

## Guardrails

1. **Never invent.** No made-up URLs, paths, fields or sources. If you don't know, leave it
   out or ask.
2. **Trust the code over a doc.** When they disagree, fix the doc in the same change.
3. **Never fabricate verification.** Agents set `generated`, not `verified`.
4. **Minimal by default.** Add a field only when it has a real value.
