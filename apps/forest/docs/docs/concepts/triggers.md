# Triggers

Triggers turn release annotations into releases. When an annotation matches a trigger's patterns, Forest releases it, either straight to the trigger's targets or through the project's pipeline.

## How triggers work

1. CI (or a person) annotates a release: `forest release annotate`, or `forest release create` without a target.
2. Forest evaluates every enabled trigger of the project against the annotation.
3. Each matching trigger releases the annotated artifact.

`forest release annotate --annotation-only` skips trigger evaluation. Since v0.3.17, `forest release create` with `--environment` or `--destination` also skips triggers **unless `--skip-commit` is supplied**. With `--skip-commit`, even `-e dev` enables triggers and can deploy prod. Released v0.3.16 requires an environment for `create`, skips triggers, and `--skip-commit` releases nothing; use `prepare` + `annotate` for its trigger flow.

## Proposed releases

A pull request preview is a proposed release. Its plan finishes without approval.
Changing the pipeline later cannot make that release deployable, and its upload
cannot be annotated again as a regular release. Merging the pull request creates
a different revision that needs its own release and plan.

## Terraform releases from the GitHub App

With the signed-source changes after v0.3.25, an opted-in Terraform destination
can get proposed releases for pull requests and normal releases for protected
branch pushes. The GitHub App connection identifies the Forest organisation.
Forage reads the destination's [GitHub source binding](../reference/configuration-files.md#github-app-source-for-terraform)
and verifies the live repository and revision; the webhook alone is not proof
that a commit is still current.

An open pull request from the same repository plans its current GitHub test
merge, not the contributor's head or the merge SHA from the webhook. A push
creates a separate release only while the signed commit is the protected
branch's tip. A merge never promotes the proposed plan into a deploy. The
protected-branch release makes its own plan and waits for approval.

GitHub does not retry a failed webhook delivery, so after v0.3.25 (server-side)
Forage also checks every opted-in branch once a minute. When a branch was
released before and its tip has had no release for three minutes, Forage
looks up the tip in GitHub's repository activity. If a normal push or merge
(not a forced push) produced it, Forage releases that tip as if its push had
arrived. It logs `GitHub push produced no release; releasing the branch tip`
and counts it in the `forage.github.push_reconciled` metric.

After v0.3.25 (server-side) a new preview starts when the pull request is
opened, reopened, edited, marked ready for review, or gets new commits,
including an empty commit. If GitHub has not computed the test merge yet,
Forage waits for it. **Re-run** on the pull request's Forest check (or
**Re-run all checks**) plans the current head again. A preview plans on a
copy of the state version it started from. When a merge applies while the
preview is planning, the preview still finishes, and its log says which
state version the plan used. Only a real release fails as stale when its
state moves.

These releases describe themselves with the commit message, author, pull request
and compare link that GitHub reports, as listed in
[what a GitHub-produced release records](../reference/configuration-files.md#what-a-github-produced-release-records).

## Pattern matching

Every pattern is a **regular expression, tested unanchored**: `--branch main` matches `feature/maintenance`. Anchor it as `^main$`. All patterns given must match. A pattern whose field is missing from the annotation does not match, and an invalid regex never matches.

| Flag | Matches against |
|---|---|
| `--branch` | commit branch |
| `--title` | annotation title |
| `--author` | source username or email |
| `--commit-message` | commit message |
| `--source-type` | source type (`ci`, `local`, `github_actions`, …) |

## Targets

| Flag | Effect |
|---|---|
| `-e`, `--env` | environment(s) to release to (repeatable) |
| `-d`, `--dest` | destination(s) to release to (repeatable) |
| `--use-pipeline` | start the project's pipeline instead |
| `--force` | cancel queued releases for the same destinations; it does **not** bypass policies |

After v0.3.25, `--use-pipeline` selects an enabled pipeline that covers every environment named by the trigger. A normal release prefers a pipeline with a deploy in a target environment. A proposed release prefers one that only plans there. Within a group Forest uses the first by name. With no environment specified, normal releases use the project's first enabled pipeline. **The selected pipeline can still have other environments.** Its stages and the artifact's declared selectors determine the destinations. Check the whole graph and each environment's branch policies.

## Examples

Deploy every CI build of `main` through the pipeline:

```bash
forest project trigger create -o my-org -p my-service \
  --name deploy-main-via-pipeline \
  --branch '^main$' --source-type '^ci$' --use-pipeline
```

Deploy release tags straight to staging:

```bash
forest project trigger create -o my-org -p my-service \
  --name tags-to-staging --branch '^v[0-9]+\.' --env staging
```

## Interaction with policies

Triggers create releases; [policies](policies.md) still apply to them. With the server enforcement changes in v0.3.17, a trigger-created release to an environment with a branch restriction is refused for a disallowed branch, and in a pipeline the stage for that environment fails. Released v0.3.16 does not enforce pipeline branch restrictions; updating only the CLI does not close that gap. `--force` never bypasses a policy.

## CLI commands

```bash
forest project trigger create -o <org> -p <project> --name <name> [patterns] [targets]
forest project trigger list   -o <org> -p <project>
forest project trigger update -o <org> -p <project> --name <name> [options]
forest project trigger delete -o <org> -p <project> --name <name>
```
