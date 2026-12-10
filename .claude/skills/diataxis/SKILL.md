---
name: diataxis
description: >
  Write, place and review user documentation by the Diataxis framework: tutorials,
  how-to guides, reference and explanation. Use before adding, moving, splitting or
  reviewing a page in the repository's documentation site, when a change needs a doc
  update and you must decide which page it belongs on, or when the user mentions
  Diataxis, docs structure, a tutorial, a how-to, a reference page or an explanation.
metadata:
  upstream: https://diataxis.fr/
---

# Diataxis

Diataxis sorts documentation by the reader's need, not by topic. Every page serves
exactly one of four needs. A page that tries to serve two serves both badly.

Where each type lives in this repository, and which check enforces it, is in
the documentation section of `AGENTS.md`. Those rules win where they differ from this skill.

## The four types

| | Acquiring skill (study) | Applying skill (work) |
|---|---|---|
| **Action** (doing) | **Tutorial**: a lesson | **How-to guide**: a recipe for a goal |
| **Cognition** (knowing) | **Explanation**: understanding | **Reference**: facts to look up |

Pick the type with two questions:

1. Is the reader **doing** something, or trying to **know** something?
2. Are they **learning** (study), or **working** on a real task (work)?

| Reader says | Type |
|---|---|
| "I'm new; show me" | Tutorial |
| "I need to get X done" | How-to guide |
| "What exactly is X / what are the options?" | Reference |
| "Why is it like this? How does it fit together?" | Explanation |

Rules and templates per type are in [references/types.md](references/types.md).
Read it before writing a new page.

## Placing a change

When code changes, find every page whose facts it changes, by type:

1. **Reference** first: flags, fields, defaults, statuses, limits. It must match the
   code exactly; generate it from the code where the repo can.
2. **How-to guides** whose steps the change alters or makes possible. A new
   capability usually needs one new guide, named by the goal ("Send deployment
   events to Dash0"), not the feature.
3. **Explanation** when the change alters how things fit together, or adds a concept
   readers need a mental model for.
4. **Tutorials** only when the change breaks a step a newcomer follows. Keep
   tutorials stable; don't add new features to them.

Link between types instead of copying: a guide links to the reference for the full
option list and to the explanation for the why. Each fact has one home.

## Splitting a mixed page

Signs a page mixes types:

- A how-to that stops to explain design history or alternatives → move that to
  explanation and link it.
- A reference page with steps or advice ("you should…") → move the steps to a guide.
- A tutorial that offers choices or covers edge cases → cut them; a tutorial has
  one path. Edge cases go to guides.
- An explanation with a full option table → move the table to reference.
- A page named by topic ("CUE configuration") holding a bit of every type → split it
  by type and name each part by what it serves.

Move the content, fix every link to it, and update the navigation and section
indexes in the same change.

## Reviewing

For each page touched, check:

- It is one type, and it sits in that type's section.
- Its title fits its type: tutorials and guides start with a verb or "Your first…";
  reference names the thing; explanation names the subject ("About…", "How … works"
  or the noun).
- It links rather than duplicates facts owned by another page.
- It is listed in the navigation and its section index.
- Commands and examples were run, or checked against `--help`, not copied from a diff.

Then run the repository's docs check (see `AGENTS.md`).
