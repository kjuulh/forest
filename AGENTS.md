# forest

forest codifies development workflows — CI, deployments, component sharing, and
CLI tool distribution — as [CUE](https://cuelang.org/) manifests. `README.md`
covers installing it.

## Using forest

How to drive the CLI — `forest.cue` and components, `forest run`, shared tools,
publishing and prereleases, releases, pipelines, triggers and policies — lives in
one place: the `forest` skill in
[`apps/forest/plugin/skills/forest/`](apps/forest/plugin/skills/forest/SKILL.md).
Read its `SKILL.md` and the reference it routes to before running forest
commands.

Releases, publishes, approvals and trigger/pipeline/policy changes act
immediately on the active context: don't run them speculatively, and confirm
with the user first.

## Keep the skill current

The skill is how agents learn forest, so a change that alters what a user or
agent sees must update it **in the same change**. That covers:

- a CLI command, flag, default, output line, error message or exit code;
- server release, trigger, pipeline or policy behaviour;
- manifest schema (`forest.cue`, `forest.component.cue`, the SDK spec);
- version, prerelease, lockfile or digest semantics, and tool selection.

How:

1. Edit the reference the change belongs to (`references/*.md`). Keep
   `SKILL.md` a short router: add to it only facts every task needs.
2. Label behaviour that isn't in a released version yet as "after v<last
   release>", and say how to detect it (usually a flag in `--help`). Keep the
   older behaviour while users may still run it. When a release ships it,
   relabel to that version.
3. Remove or correct anything the change makes false. A fixed bug must not
   stay taught as current behaviour.
4. Update the matching page under `apps/forest/docs/docs/` too.
5. Run `claude plugin validate --strict .` and
   `claude plugin validate --strict apps/forest/plugin`. If an example
   changed, prove it with the real CLI instead of copying it from the diff.

## This repo

- [`apps/forest/`](apps/forest/) — the `forest` CLI and its libraries (`apps/forest/CLAUDE.md` has the development rules)
- [`apps/forage/`](apps/forage/) — the managed web UI at [forest.understory.sh](https://forest.understory.sh)
- [`apps/forest/examples/`](apps/forest/examples/) — a worked example per project shape
- [`apps/forest/components/forest/sdk/spec.cue`](apps/forest/components/forest/sdk/spec.cue) — the published SDK schema; the authoritative definition of every manifest type
- [`apps/forest/docs/docs/`](apps/forest/docs/docs/) — the docs site; check a command's `--help` before copying an example

`apps/forest/cue/forest-sdk/spec.cue` is an older copy of that schema and lags
behind it — read the `components/` one.

`cue` and `gh` must be on `PATH`. Deploying forest and forage is CI's job on push
to `main`; see `README.md`.

## Knowledge bundle

[`docs/`](docs/index.md) at the repository root is an [OKF v0.2](https://okf.md/spec/) bundle of decisions taken and how forest and forage work. It is for maintainers and agents; the user documentation site is separate (see Documentation site). The `okf-open-knowledge-format` skill in `.claude/skills/okf` has the format. These are this repo's rules on top of it:

1. **Frontmatter**: `type`, `title`, `description`, `resource` (the code it describes, as a GitHub URL on `main`), `tags`, `status`, and `generated: { by: claude-code/<model id>, at: <UTC timestamp> }`. Only a human sets `verified`, as `{ by: human:<github login>, at: <UTC timestamp> }`.
2. **Types**: `Decision`, `Flow`, `Architecture`, `Glossary`, `Service`, `API`, `Integration`.
3. **Index, no log**: list each doc in its directory's `index.md` with its exact title and description. Git keeps the history.
4. **Links** are bundle-absolute (`/decisions/integration-events.md`). Outside sources go in `sources`, with a footnote named by the source's `id`.
5. **Decisions change in place**: `draft` while proposed, `stable` once accepted, `deprecated` with `superseded_by` when replaced.
6. Change a doc in the same change as the code it describes. When code and doc disagree, the code wins: fix the doc.

`mise run docs:check` checks OKF conformance; the rules above are reviewed, not enforced by a script. Bundle-absolute links resolve in OKF tools, not in GitHub's file view.

## Documentation site

[`apps/forest/docs/docs/`](apps/forest/docs/docs/) is the user documentation, organised by [Diataxis](https://diataxis.fr/). The `diataxis` skill in `.claude/skills/diataxis` has the four types and how to write each. Each top-level directory holds one type:

| Directory | Type | For a reader who… |
|---|---|---|
| `getting-started/` (and `quickstart.md`) | Tutorial | is new and learning by doing |
| `guides/` | How-to guide | has a goal and needs the steps |
| `reference/` | Reference | needs exact facts: commands, schema, files, APIs |
| `concepts/` | Explanation | wants to understand how Forest works and why |
| `architecture/` | Explanation | maintains or operates Forest itself |

1. A page is one type and sits in that type's directory. Split a page that mixes types.
2. List every page in its directory's `index.md` and in the `nav` of `apps/forest/docs/mkdocs.yml`.
3. Decisions go to the knowledge bundle, not the site; a concept page can link the decision.
4. A user-visible change updates the site in the same change: reference always, plus the guide or concept it alters.

`mise run docs:check` enforces rule 2 and the directory layout; CI runs it as `docs structure`. Types and splits are reviewed.

## Persistence

All new state is event-sourced with mire, and secret material never enters an event. Read [docs/architecture/persistence.md](docs/architecture/persistence.md) before adding a table, a migration or a write path.
