# CI/CD Integration

Forest is designed to be driven from CI/CD pipelines. This guide covers common integration patterns.

## Authentication

Generate a token for CI/CD:

```bash
# One-time setup. Writes the raw token to stdout and everything else to
# stderr, so it pipes straight into a secret store without leaking:
forest auth token create --name "ci-bot" | gh secret set FOREST_TOKEN --repo <org>/<repo>
```

:::note
This is a *personal* access token — it carries the permissions of whoever
created it. Prefer one created by an account that only holds the access CI
actually needs. A job that only publishes components can use an organisation
OAuth app with the `client_credentials` grant and the `components:publish`
scope instead ([Authentication](../getting-started/authentication.md#oauth-apps));
that scope cannot release.
:::

Set the token in your pipeline:

```bash
export FOREST_TOKEN="<your-app-token>"
export FOREST_SERVER="https://forest.example.com:4040"
```

`FOREST_TOKEN` is read directly by the gRPC auth interceptor and bypasses the
interactive login entirely — no browser, no refresh, no local state file. It is
the only credential a CI publish needs.

Forest never prompts for credentials during a publish. An unattended run with
no token fails immediately, before any upload, with a message naming what is
missing rather than a transport error from somewhere inside the interceptor.

## Publishing a component on a tagged release

Publishing a component from CI is a reusable workflow rather than something
each repo assembles itself:

```yaml
# .github/workflows/release.yml in the component's repo
name: Release
on:
  push:
    tags: ["v*"]

jobs:
  publish:
    uses: understory-io/forest/.github/workflows/forest-publish.yml@main
    with:
      tag: ${{ github.ref_name }}
      context-name: understory-prod
      server: https://api.forest.understory.sh
    secrets:
      forest-token: ${{ secrets.FOREST_TOKEN }}
      # Org-wide secret, already visible to every private repo.
      forest-repo-token: ${{ secrets.GO_PRIVATE_MODULES_PAT }}
```

That workflow owns a three-job shape — resolve the version, build across a
matrix of runners, then publish once — and you want it whenever the component
has to be built on more than one machine.

### Publishing from a workflow you already have

When the repo already builds its own binaries, the whole of the above collapses
to a step:

```yaml
- run: mise run dist                  # whatever this repo builds with

- uses: understory-io/forest/.github/actions/setup-forest@v0.3.5
  with:
    version: v0.3.5
    gh-token: ${{ secrets.GO_PRIVATE_MODULES_PAT }}
    token: ${{ secrets.FOREST_TOKEN }}

- uses: understory-io/forest/.github/actions/publish@v0.3.5
```

It reads the component and version out of `forest.cue`, checks a binary exists
for the runner's own platform — `forest publish` derives the manifest by
executing that one and asking it to describe itself, so a runner outside the
built set fails deep inside the publish otherwise — publishes, and then asks the
registry for the version back rather than trusting the publish's exit code.

`version:` overrides `forest.component.version`, and `dry-run: true` runs the
whole preflight without contacting the registry. What it deliberately does not
do is build: an action cannot fan out a matrix or gather artifacts from legs
that ran on other runners, and a repo knows how to build itself anyway.

### The version comes from `forest.cue`

`forest.component.version` is the source of truth. The workflow does not set
it — it *checks* it, and fails if the tag implies a version the manifest does
not declare.

Keeping the two in step is release-please's job. Annotate the version line so
its `generic` updater rewrites it:

```cue
forest: component: {
    name:    project.name
    version: "0.1.7" // x-release-please-version
}
```

```json
// release-please-config.json
{
  "packages": {
    ".": {
      "release-type": "simple",
      "package-name": "mytool",
      "include-component-in-tag": false,
      "extra-files": [{ "type": "generic", "path": "forest.cue" }]
    }
  }
}
```

Merging the release PR bumps the manifest and pushes the tag in one commit, so
the tag and the published version cannot drift apart. The updater only touches
the annotated line — a dependency pinned elsewhere in the file is left alone.

### Prereleases override the manifest

A semver prerelease tag (`v0.2.0-rc.1`, `v0.1.7-ci.1`) is the one case where
the tag wins. This exists so the pipeline can be exercised, or a release
candidate cut, without a commit bumping the manifest. The workflow passes the
version through `FOREST_COMPONENT_VERSION`. `forest publish` publishes under
it, and a build run by one of forest's rust/go/docker build components
(`forest run build`) stamps it into the binary, so the two agree.

Doing this by hand:

```bash
export FOREST_COMPONENT_VERSION=0.2.0-rc.1
forest run build && forest publish
```

A component that builds its own binary (`upload.type: "prebuilt"`, built by
e.g. `mise run dist`) gets no stamping from forest. Its build script has to
read the version itself. `forest components version` prints the version
`forest publish` would use from that directory, with the same precedence:

```bash
export FOREST_COMPONENT_VERSION=0.2.0-rc.1
VERSION=$(forest components version) mise run dist   # stamp "$VERSION" into the binary
forest publish
```

Precedence is `--version` > `FOREST_COMPONENT_VERSION` > `forest.cue`. Prefer
the environment form: `--version` reaches the upload but not the build, leaving
the binary reporting the manifest's version. `forest publish` warns when it
detects this.

A published prerelease does not reach anyone who did not ask for it. A bare
`<org>/<name>` resolves to the highest stable release, and the org tool
catalogue lists stable releases only. A tool with only prereleases is installed
by exact version or by opting in with `forest global add <org>/<name>
--prerelease`; see [`forest global add --prerelease`](../reference/cli.md#forest-global-add-prerelease).

A currently published version cannot be overwritten, prereleases included, so
each new build needs a new number: `0.2.0-rc.1`, then `0.2.0-rc.2`. Admin unpublish
permits version reuse; an exact pin alone is not lifetime content identity.
SemVer orders the numeric parts numerically, so `rc.10` follows `rc.9`.

### The build runs in CI, not on the registry

The registry hosts binaries; it does not build them. `forest run build`
dispatches the depended-on build component, which writes
`.forest/component/output/<os>/<arch>/<name>`, and `forest publish` uploads
whatever it finds there. So the runner needs the component's toolchain, and the
build must happen before the publish. The reusable workflow does both.

By default one Linux runner cross-compiles the entire declared matrix, which is
right for anything that cross-compiles cleanly (pure Go with CGO off, most
Rust). When a platform has to be built natively — a cgo dependency on a system
framework, an awkward native crate — split the build across runners and let each
leg build its own share:

```yaml
    with:
      build-matrix: >-
        [{"name":"linux","runner":"ubuntu-latest","targets":"linux/amd64,linux/arm64"},
         {"name":"macos","runner":"macos-latest","targets":"macos/arm64"}]
```

Each leg sets `FOREST_BUILD_TARGETS` to its `targets`, uploads its artifacts,
and the single publish job reassembles them. A selector naming a platform the
component does not declare is an error, so a typo fails the leg instead of
quietly leaving a hole in the published platform set.

The publish runner must itself be one of the built platforms: `forest publish`
derives the manifest by executing the freshly built binary for its own platform
and asking it to describe itself.

### Re-running a tag

Safe. The registry refuses a version that is already published, so a re-run
fails cleanly rather than double-publishing or overwriting. A half-finished
upload is rolled back by the CLI's abort-on-drop guard, which frees the version
to be retried.

### Adding this to a new repo

1. Annotate `forest.cue` and add `release-please-config.json` +
   `.release-please-manifest.json` as above, seeding the manifest with the
   version already published.
2. Copy `release-please.yml` and `release.yml` from
   [pgjump](https://github.com/understory-io/pgjump/tree/main/.github/workflows).
3. Add the secrets below.
4. Ensure the repo's toolchain is pinned in `mise.toml`, including `cue` —
   forest shells out to it and does not vendor it.

| Secret | Why |
|---|---|
| `FOREST_TOKEN` | Forest token with write access to the org. `forest auth token create --name <repo>-ci`. **The only one you have to create.** |
| `GO_PRIVATE_MODULES_PAT` | Org-wide, visible to every private repo — no setup. Pass it as `forest-repo-token`: `install.sh` fetches the CLI with `gh release download` from the **private** forest repo, and the caller's automatic `GITHUB_TOKEN` is scoped to the calling repository only. The same secret doubles as the private-Go-module PAT for components that need one. |
| `RELEASE_PR_GITHUB_ACTIONS_WORKFLOW` | Org-wide, no setup. Used by release-please. It has to be a PAT (or app token) rather than `GITHUB_TOKEN` — a tag pushed with `GITHUB_TOKEN` does not trigger other workflows, so the release would tag but never publish. |

`understory-io/forest` must also allow its workflows to be used by other
repositories in the org (Settings → Actions → Access).

## Basic Pipeline

### GitHub Actions

Inside understory there are two composite actions in `understory-io/forest`, and
a pipeline should reach for those before writing any of this out by hand:

```yaml
name: deploy
on:
  push:
    branches: [main]

jobs:
  deploy:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4

      - uses: understory-io/forest/.github/actions/setup-forest@v0.3.5
        with:
          version: v0.3.5
          gh-token: ${{ secrets.GO_PRIVATE_MODULES_PAT }}
          token: ${{ secrets.FOREST_TOKEN }}

      # Whatever this repo builds with, plus the render forest needs.
      - run: forest release prepare

      - uses: understory-io/forest/.github/actions/release@v0.3.5
```

Building stays in your workflow — a repo knows whether it has an image to push,
a binary to compile, or nothing at all, and the action would only get in the
way of that. What the action does own is the release: it derives the commit,
branch, message, version, run URL and repo URL from the environment the runner
is already sitting in, reads the organisation and project from `forest.cue`,
and attributes the release to whoever wrote the commit — see
[Who a release is attributed to](#who-a-release-is-attributed-to).

Leaving `environment` unset annotates and stops, which is what a project driven
by [triggers](../concepts/triggers.md) wants. Set it to release explicitly.

The rest of this section spells the same thing out longhand, for pipelines that
are not GitHub Actions or not inside understory.

```yaml
name: Deploy
on:
  push:
    branches: [main]

jobs:
  deploy:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4

      - name: Install Forest
        run: cargo install forest-cli

      - name: Annotate Release
        env:
          FOREST_TOKEN: ${{ secrets.FOREST_TOKEN }}
          FOREST_SERVER: ${{ secrets.FOREST_SERVER }}
        run: |
          forest release annotate \
            --organisation my-org \
            --project-name my-service \
            --context-title "${{ github.event.head_commit.message }}" \
            --commit-sha "${{ github.sha }}" \
            --commit-branch "${{ github.ref_name }}" \
            --source-type ci \
            --run-url "${{ github.server_url }}/${{ github.repository }}/actions/runs/${{ github.run_id }}"
```

## Releasing a service that already exists

For a long-running service whose infrastructure someone else owns — an ECS
service defined in an infrastructure repo, say — the whole of CI is a thin
`uses:` block:

```yaml
# .github/workflows/ci.yml
jobs:
  release:
    needs: [test, build-and-push]
    uses: understory-io/forest/.github/workflows/service-release.yml@stable
    secrets: inherit
```

That is the entire deploy configuration in the repo. Every service calls the
same workflow, so a fix reaches all of them at once, and onboarding the next
one is this block plus a `forest.cue`.

Note the absence of a branch condition. The workflow annotates and stops, and
an annotation deploys nothing by itself — which branch may reach which
environment belongs to the trigger (`--branch '^main$'`) and to the project's
policies, which take a `--branch-pattern` of their own.

An `if: github.ref == 'refs/heads/main'` on the caller duplicates that decision
into every repo's YAML, and the two can then disagree: a repo whose `if:` says
`main` while its trigger says `^release/.*$` silently never deploys, and nothing
reports the conflict. The cost of leaving it off is that a feature branch also
uploads its artifact and records an annotation — intended, since it lets you see
what was built before deciding to promote it, but not free.

### Where the release actually goes

The workflow annotates and stops. The project's trigger — by convention
`deploy-main-via-pipeline` — fires the project's pipeline off that annotation:

```console
$ forest project trigger create --organisation understory --project my-service \
    --name deploy-main-via-pipeline --branch '^main$' --source-type '^ci$' --use-pipeline

$ forest project pipeline create --organisation understory --project my-service \
    --name dev-then-prod --stages-json '{
      "deploy-dev":  {"type": "deploy", "environment": "dev"},
      "deploy-prod": {"type": "deploy", "environment": "prod", "depends_on": ["deploy-dev"]}
    }'
```

Which environments a release reaches, and in what order, is therefore
configuration on the project rather than YAML copied between repos. Adding a
dev stage to a service that has just become healthy in dev touches no CI at
all.

`source-type: ci` is load-bearing rather than decorative: a trigger matching
`^ci$` will not fire without it, and an annotation made from a laptop does not
match — so it records a release without deploying anything.

Do not also pass an `environment` to the release action. Releasing from CI as
well as from the trigger will double-fire or race it.

### The destination names a place, not a service

A destination is an account, a region, a cluster — shared by every project
releasing there — so it carries no service name. What service *this* repo is
belongs to the repo, and travels with the release as config:

```cue
project: env: "prod": {
    destinations: [{destination: "^prod/.*$", type: "forest/generic@1"}]
    config: service: "my_service"
}
```

`forest release prepare` renders that to `forest/config.json`, and forest merges
it over the destination's metadata before the release runs, with the project
winning. One destination per place then serves every service in it.

A value only CI knows, such as the image tag the build pushed, goes in through
`set`. Each line is trimmed and passed to `forest release prepare` as one
`--set` value, never evaluated by the shell. It is not for secrets: values are
echoed to the log and recorded on the annotation. `config.<key>=<value>` sets a generic destination's block on every
environment, which is how the ECS provider's `pin_image` strategy learns the
exact tag to deploy:

```yaml
jobs:
  release:
    needs: [test, build-and-push]
    uses: understory-io/forest/.github/workflows/service-release.yml@stable
    secrets: inherit
    with:
      set: |
        config.image_tag=${{ needs.build-and-push.outputs.image-tag }}
```

Pass the tag the build job pushed, not one re-derived from the commit. A
generic destination does not hand the provider the release's commit SHA, so an
`image_tag_template` containing `{sha}` cannot resolve there. Because the
override reaches every environment, each one needs `strategy: "pin_image"`:
the provider rejects pin-only keys under its default strategy.

### Releasing a Lambda

A Lambda built from `understory/lambda` takes the image tag through
`image-component`, and `image-exists` makes the release fail when the build
never pushed that image:

```yaml
jobs:
  release:
    needs: [build]
    uses: understory-io/forest/.github/workflows/service-release.yml@stable
    secrets: inherit
    with:
      image-component: understory/lambda
      image-tag: ${{ github.sha }}
      image-exists: 763173895271.dkr.ecr.eu-west-1.amazonaws.com/my-function:${{ github.sha }}
```

`image-tag` only rewrites a tag string, so without the check a release can
point the function at an image that does not exist. For an ECR reference the
workflow logs in to the registry the reference names with the
`AWS_ACCESS_KEY_ID` and `AWS_SECRET_ACCESS_KEY` secrets, which is why
`secrets: inherit` matters here. The keys are used by that one step only. Any other registry must be readable without logging in. Both
`image-exists` and the default CLI of v0.3.21, which syncs a project's preset
tags on annotate, are on `stable` once forest moves it past this change.

### Why CI does not wait

Because the destination does. An ECS provider, for instance, holds a rollout to
`deployments == 1 && running == desired`, treats a deployment-identity change
at the end as a rollback, and treats its own timeout as failure.

That last point matters more than it looks: `aws ecs wait services-stable`
returns **success** after a circuit-breaker rollback, because a rolled-back
deployment is itself perfectly stable. A CI step that shells out to it reports
green while the old code keeps running. Leaving the wait to the destination is
what makes a dev-then-prod pipeline meaningful — dev has to genuinely converge
before prod is touched.

### `@stable`, not a version tag

`stable` is a branch forest moves deliberately — not on every release. A version
tag would be safer read in isolation and worse in practice: every service
calling the workflow would need its own bump commit to pick up a fix, so the
callers would drift apart exactly the way copy-pasted jobs do. That is the
problem the reusable workflow exists to solve, and pinning each caller would
reintroduce it one level up.

The pinning has not gone away, it has moved. `forest-version` inside the
workflow is an exact version, bumped in the same change that moves `stable`, so
the decision "this forest release is safe to deploy with" is made once rather
than twelve times or not at all.

To move it:

```console
$ git push origin <sha>:refs/heads/stable --force-with-lease
```

Point it at a commit that has been released *and* whose `install.sh` has
finished uploading — `setup-forest` resolves a version, and a release whose
assets are still in flight is not usable yet.

A repo that wants to opt out of the channel can pin the reference itself
(`@v0.3.9`); nothing stops it, and a service under active incident is a
reasonable place to do that.

### Inputs

| Input | Default | Why you would change it |
|---|---|---|
| `forest-version` | `v0.3.21` | An exact version, never `latest`. Callers track the workflow through `@stable`, so this is the one place "which forest CLI deploys our services" is decided. `v0.3.20` is the floor for a project that takes its trigger and pipeline from a preset: older CLIs do not sync `project.metadata.tags` on annotate. |
| `cue-version` | `v0.17.1` | `forest release prepare` shells out to `cue`; forest does not vendor it. |
| `deno-version` | `v2.9.7` | For components whose prepare hooks run on Deno. |
| `working-directory` | `.` | The project's `forest.cue` lives in a subdirectory. |
| `image-tag` | empty | Pin the image the build pushed: sets `<image-component>.image.tag`. |
| `image-component` | `understory/service` | The component `image-tag` sets, such as `understory/lambda` or `understory/ecs-service`. |
| `image-exists` | empty | A full image reference the release refuses to go ahead without. Needs docker with buildx on the runner (`ubuntu-latest` has it). |
| `set` | empty | Extra `forest release prepare --set` values, one per line. Not for secrets. |
| `runs-on` | `ubuntu-latest` | The job builds nothing, so it has no reason to occupy a self-hosted build machine. |

`secrets: inherit` passes `FOREST_TOKEN` and `GO_PRIVATE_MODULES_PAT`, and, when
`image-exists` names an ECR image, `AWS_ACCESS_KEY_ID` and
`AWS_SECRET_ACCESS_KEY`. They are org-level secrets with private visibility, so
a private repo needs no setup of its own; a public one will not receive them.

## Trigger-Based Flow

The recommended pattern is to use [triggers](../concepts/triggers.md) instead of explicit release commands in CI. Your CI pipeline only annotates — triggers handle the rest:

```yaml
# CI only annotates
- name: Annotate
  run: |
    forest release annotate \
      --organisation my-org \
      --project-name my-service \
      --context-title "$(git log -1 --format=%s)" \
      --commit-sha "$(git rev-parse HEAD)" \
      --commit-branch "$(git branch --show-current)" \
      --source-type ci
```

Configure triggers on the server side:

```bash
# Auto-deploy to staging on main
forest project trigger create --name ci-staging \
  --branch "^main$" \
  --source-type "^ci$" \
  --env staging

# Deploy release tags through the pipeline (all of its stages, prod included)
forest project trigger create --name ci-prod \
  --branch "^v[0-9]" \
  --source-type "^ci$" \
  --use-pipeline
```

This separates **what** gets deployed (CI annotation) from **where** and **how** (server-side triggers and policies).

## Explicit Release Flow

For an explicitly requested direct staging release, first prepare and annotate with `--annotation-only`, retaining the printed slug as `SLUG`. Otherwise annotation can also start a trigger-driven pipeline, including prod. Do not combine trigger dispatch and the separate release below.

```yaml
- name: Release to staging
  run: |
    forest release release "$SLUG" \
      --organisation my-org \
      --project my-service \
      --environment staging

- name: Wait for staging
  run: |
    forest release show "$SLUG" --follow
```

## Policy Evaluation

Use policy evaluation as a partial environment/branch diagnostic, not a release authorization or CI gate. It has no artifact selector: soak describes the latest successful deploy of **any artifact**, not the one being released. PASS does not prove that artifact soaked, an unrelated newer deploy can cause FAIL, and the command exits 0 even with failed policies. The server evaluates the actual artifact during release.

```yaml
- name: Check policies
  run: |
    forest project policy evaluate \
      --organisation my-org \
      --project my-service \
      --target-environment prod --branch "$GITHUB_REF_NAME"
```

## Who a release is attributed to

A release shows a person — the avatar and name on each release in the timeline
come from `source_user`. Getting that right takes some care in CI, because two
different people are involved and only one of them is obvious.

The **actor** is whoever the token authenticated. In CI that is the owner of
`FOREST_TOKEN`, which is one person for every repo that shares the secret. The
**author** is whoever wrote the commit. Left to itself the server can only see
the actor, so every release from every project ends up wearing the same name.

`--detect` closes that gap. It works the author out of the environment, in
order: the GitHub Actions event payload at `GITHUB_EVENT_PATH` (which carries
`head_commit.author`, the same payload a webhook receiver is sent), then
`GITHUB_ACTOR`, then the commit itself.

```bash
forest release annotate \
  --organisation my-org \
  --project-name my-service \
  --source-type ci \
  --detect
```

The `release` composite action passes it by default; there is no reason not to.

What it finds is recorded verbatim on the annotation under `forest.author.*`
metadata, and the server links that to a forest account — preferring the GitHub
account id, which survives a rename, and falling back to a verified email. A
commit by somebody with no forest account still shows their name, just without
an avatar. It never silently falls back to the token's owner.

`--source-username` still wins outright if you would rather say than detect.

:::note
The author is display attribution, not an authentication claim. `source.user_id`
on the annotation stays the actor — the credential that actually made the call —
and that is what an audit should read.
:::

## Preview a prepared change

Use the CLI and server support after v0.3.25; check that
`forest release annotate --help` lists `--proposal`. Run the same preparation
and `--set` overrides as the merge job, but submit the artifact for a plan
instead of annotating it as `ci`. OpenTofu runs in Forest, not in Actions.

In Forest, enable a pipeline with a **plan** stage for the destination's
environment. Add a trigger with `use_pipeline: true`, that environment, the
source-type pattern `^github_pull_request$`, and a branch pattern matching the
PR's **base** branch (e.g. `^main$`). Keep the existing `^ci$` merge trigger
and pipeline separate. Use the usual destination plan credentials. For GitHub
checks and comments, connect the repository through the organisation's
[GitHub App installation](../reference/integration-events.md#github-pr-rollout-status).
Do not set `forest_github_source` on these destinations: the CLI, not the
webhook, supplies the artifact.

In a GitHub Actions workflow triggered by `pull_request`, use a job like this.
Pin the CLI version that includes `--proposal` in `FOREST_CLI_VERSION`.
Use an organisation app token or a member token that can upload and annotate
releases; a read-only OAuth scope does not grant those permissions.

```yaml
jobs:
  preview:
    if: github.event.pull_request.head.repo.full_name == github.repository
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v6
      - uses: understory-io/forest/.github/actions/setup-forest@v0.3.25
        with:
          version: ${{ vars.FOREST_CLI_VERSION }}
          gh-token: ${{ secrets.GO_PRIVATE_MODULES_PAT }}
          token: ${{ secrets.FOREST_TOKEN }}
      - run: forest release prepare
      - run: forest release annotate --proposal --detect --context-title "Pull request preview"
```

The default checkout builds the PR test merge. `--detect` reads the PR from the
event; Forest records the commit actually checked out. Don't switch this job to
`pull_request_target`: it runs preparation with CI credentials. Use the same
two commands locally, without `--detect` if there is no event. A matching trigger
still starts a plan; without a PR, read it with `forest release show <slug>`.

## Release Context

The annotation captures rich metadata about the CI context:

| Flag | Description | Example |
|------|-------------|---------|
| `--source-type` | Where the release came from | `ci`, `manual`, `webhook` |
| `--detect` | Work the author out of the CI environment | see above |
| `--source-username` | Attribute to a specific user | `ci-bot` |
| `--source-email` | Email of the triggerer | `ci@example.com` |
| `--run-url` | Link back to the CI run | GitHub Actions URL |
| `--context-title` | Human-readable title | Commit message |
| `--context-description` | Longer description | PR body |
| `--context-web` | Link to the change | Commit URL |
| `--context-pr` | Pull request link | PR URL |
| `--commit-sha` | Exact commit | `abc123def` |
| `--commit-branch` | Source branch | `main` |
| `--commit-message` | Full commit message | `Add feature X` |

## Image Tagging with `--set`

The `--set` flag on `forest release create` lets CI override config values without modifying `forest.cue`. This is the recommended way to pin image tags from CI:

```bash
# In your CI pipeline (e.g. Dagger, GitHub Actions, Drone):
IMAGE_TAG=$(git rev-parse --short HEAD)

# Build and push the image
docker build -t git.example.io/org/my-service:$IMAGE_TAG .
docker push git.example.io/org/my-service:$IMAGE_TAG

# Annotate with the exact tag that was just built; the project's trigger
# releases it, usually through the pipeline (add --env dev to release dev only)
forest release create --source-type ci \
  --set my-org/service.tag=$IMAGE_TAG
```

Your `forest.cue` keeps `tag: "latest"` as a sensible default for local development, while CI always pins to the exact build:

```cue
config: {
    name:  "my-service"
    image: "git.example.io/org/my-service"
    tag:   "latest"  // overridden by CI via --set
}
```

Multiple overrides can be combined:

```bash
forest release create --source-type ci \
  --set my-org/service.tag=$IMAGE_TAG \
  --set my-org/service.env_vars.BUILD_SHA=$COMMIT_SHA
```

All `--set` overrides are recorded in the release annotation metadata for audit purposes.

## Event Streaming

Subscribe to release events for notifications or dashboards:

```bash
forest notifications listen \
  --organisation my-org \
  --project my-service
```
