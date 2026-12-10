# The four types

## Tutorial

A lesson that takes a newcomer through doing something real, so they gain
confidence and a first feel for the product. The author is responsible for the
reader's success.

- One path, no choices. Every step works when followed exactly.
- Show the result after each step ("You should see…"), so the reader knows it worked.
- Don't explain beyond a sentence; link to explanation for more.
- Don't teach edge cases, options or best practice. Leave those to guides.
- Keep it stable: tutorials break silently when the product changes, so test them.

```markdown
# Your first release

In this tutorial you will release a project to a dev environment and watch it roll out.

## Before you start
<what they need, with links to install steps>

## 1. <Do the first thing>
<command>
You should see:
<output>

## 2. …

## What you did
<two or three lines; links to the next tutorial and to concepts>
```

## How-to guide

Directions that get a competent reader to a goal they already have. The reader is
responsible for choosing the goal; the guide for the route.

- Title it by the goal, starting with a verb: "Send deployment events to Dash0".
- Start with what the reader needs (access, versions), then numbered steps.
- Allow real-world branches ("If the project already has a trigger…"), but stay on
  the goal. No teaching, no history.
- Link to reference for the full options instead of listing them all.
- End when the goal is reached, with how to check it worked.

```markdown
# <Verb> <goal>

<one sentence: when you'd do this>

## Before you start
- <permission, version, prerequisite>

## Steps
1. …
2. …

## Check it worked
<command and expected result>

## Related
- <reference page>, <explanation page>
```

## Reference

Facts about the machinery, described neutrally, for a reader who is working and
needs to look something up.

- Structure it like the thing it describes: one section per command, resource,
  field or status.
- Be complete and exact: types, defaults, limits, errors. Match the code; generate
  from it where possible.
- No steps, opinions or "you should". A short usage example per item is fine.
- Consistent layout across items, so readers can scan.

```markdown
# <Thing>

<one sentence: what this page lists>

## <item>

| Field | Type | Default | Meaning |
|---|---|---|---|

Example:
<minimal example>
```

## Explanation

Discussion that builds understanding: why things are the way they are, how parts
relate, what the alternatives and trade-offs were.

- Title it by the subject: "Presets", "How releases work", "About secret rotation".
- Give context, reasons and connections. Opinions and history belong here.
- No step-by-step instructions and no exhaustive option lists; link to guides and
  reference.
- It can be read away from the keyboard.

```markdown
# <Subject>

<what this is and why it matters, in a short paragraph>

## How it works
## Why it is like this
## How it relates to <other concept>
## Related
```

## Not documentation

Some content is none of the four and does not belong in the documentation site:

- **Decisions and design records** go to the repository's decision log (the OKF
  bundle in `docs/`, where there is one). An explanation page can summarise the
  outcome and link the decision.
- **Status, roadmaps and changelogs** go to pull requests, release notes or the
  issue tracker.
- **Agent-only instructions** go to `AGENTS.md` or a skill.
