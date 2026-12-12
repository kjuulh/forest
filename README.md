# Forest - developer platform

Codify your development workflows; CI, deployments, component sharing as
[CUE](https://cuelang.org/) manifests, then share them across your team.

## Install

*Prerequisites*

- `gh` GitHub cli
- `cue` Cuelang (yaml and golang had a baby)

To install forest run the below command, it will install forest as a cli, and set your current profile to run against the production instance of forest.

```bash
gh release download --repo understory-io/forest --pattern install.sh -O - \
  | FOREST_PROFILE='name=understory-prod,server=https://api.forest.understory.sh' bash
```

Next you need to add it to `.zshrc` to get full cli support

```bash
echo 'eval "$(forest shell zsh)"' >> ~/.zshrc
```

Optionally run `forest shell install` to put forest's global tools on your
`PATH` so you can run them directly (reverse with `forest shell uninstall`).

### Tool shell integrations load themselves

You don't need a line per tool in your `.zshrc`. A tool that ships shell
integration — completions, a wrapper function, a `cd`-ing helper — declares it in
its own component manifest, and the single `eval "$(forest shell zsh)"` above
loads all of them.

Component side, in the tool's `forest.cue`:

```cue
forest: component: sdk.#ForestComponent & {
	name:    project.name
	version: "0.5.0"

	// Forest runs `awslogin shell <shell>` once when the tool is fetched,
	// caches the output, and serves it from `forest shell <shell>`.
	include: shell: init: {
		zsh: ["shell", "zsh"]
		bash: ["shell", "bash"]
		fish: ["shell", "fish"]
	}
}
```

User side: nothing. New shells pick it up.

**Why this exists.** Global tools install *lazily* — a shim downloads its binary
the first time it runs. That is the right trade for `gitnow status`, but an rc
file full of

```zsh
eval "$(gitnow init zsh)"      # ← on a cold cache each of these downloads a
eval "$(awslogin shell zsh)"   #   multi-MB binary before your prompt appears
```

turns a cold cache into a serial download queue with your prompt stuck behind it.
Declaring the integration inverts that: forest captures each script *once*, when
the tool is fetched, and concatenates them into one cached file. Shell startup
became a single file read — no process per tool, and no download on the critical
path ever.

| | cold cache, first shell | warm cache |
|---|---|---|
| `eval "$(<tool> …)"` per tool | 2.2–3.4 s | 65 ms |
| component-declared | **46–58 ms** | **20 ms** |

On a cold cache the prompt appears immediately, a detached warm downloads the
tools, and the integrations load into the shell you're already sitting in as soon
as they land.

Useful knobs:

- `forest global warm` — foreground warm with progress; worth running after
  `forest global update` bumps versions.
- `forest global warm --background --quiet` — what the emitted block calls: it
  detaches, prints nothing, and is throttled so opening ten terminals costs one
  warm.
- `FOREST_NO_SHELL_INTEGRATION=1` turns the whole thing off — nothing sourced, no
  warm started, the rest of your rc file untouched. Reach for this first if a new
  shell starts misbehaving: the block sources each tool's own integration script,
  so setting this and opening a new shell tells you in one step whether forest is
  involved.
- `FOREST_NO_GLOBAL_WARM=1` disables background warming;
  `FOREST_GLOBAL_WARM_INTERVAL_SECS` overrides the 30-minute throttle.
- `forest-init <tool> <args…>` — the escape hatch for the two cases forest can't
  discover: a tool that isn't a forest component (installed via cargo, brew, …),
  or a forest tool whose component hasn't declared `include.shell` yet. It
  replaces `eval "$(<tool> …)"` without ever blocking a cold shell:

  ```zsh
  eval "$(forest shell zsh)"       # defines forest-init — must come first
  forest-init kignore init zsh     # cargo-installed, not a forest component
  ```

bash and fish work the same way via `forest shell bash` / `forest shell fish`.

## Logging in

Either create an account or sign in, both can be done entirely in the terminal if wanted

```bash
forest auth login
```

### Keeping forest up to date

```bash
forest self update    # upgrade to latest
```

A one-line nag also prints at the end of every command when a newer release
exists (cached 24h; suppress with `FOREST_NO_UPDATE_CHECK=1` or `CI=true`).

**Since v0.3.17** (check: `forest self update --help` lists `--prerelease`),
forest itself has prereleases:

```bash
forest self update                  # latest stable; never steps down to an older one
forest self update --prerelease     # highest release usable on this platform, including prereleases
forest self update v0.3.15          # exact release; permits a deliberate downgrade
```

`--prerelease` applies only to that run. `FOREST_PRERELEASE=1`, which already
makes global tools follow prereleases, does the same for `self update`,
`self check` and the nag while it is set; unset it to go back to stable.
`forest --version` names the commit a release was built from. Cutting a forest
prerelease is described in [`RELEASING.md`](RELEASING.md).

### Using forest with Claude Code

This repo ships a Claude Code plugin with a `forest` skill. It teaches agents the
real commands for `forest.cue`, components, tools, publishing and pipeline-first
releases, and what to check before anything changes shared state.

```text
/plugin marketplace add understory-io/forest
/plugin install forest@forest
```

To try an unmerged change, use your checkout's absolute path as the marketplace
instead. [Using Forest with Claude Code](apps/forest/docs/docs/getting-started/claude-code.md)
covers checking that it loaded, updating, and dx-claude's older Forest skills,
which compete with this one rather than redirecting to it. The skill lives in
[`apps/forest/plugin/`](apps/forest/plugin/); change it with the CLI.

## What's here

- [`apps/forest/`](apps/forest/) — the `forest` CLI and supporting libraries
- [`apps/forage/`](apps/forage/) — the managed web UI ([forest.understory.sh](https://forest.understory.sh)). Directory name remains `forage` for now; the crate hasn't been renamed.
- [`apps/forest/docs/docs/`](apps/forest/docs/docs/) — user docs: concepts, how-to guides and reference, for example [sending deployment events to Dash0](apps/forest/docs/docs/guides/integration-event-sinks.md)
- [`docs/`](docs/index.md) — decisions taken and how forest and forage work, for maintainers

## Deploying forest and forage

Pushes to `main` build `ghcr.io/understory-io/{forest,forage}:main-<sha>`
(and move `:main` and `:latest`), resolve the images that run built to
digests, and roll the matching ECS services out **dev first**:
`platform-dev` (`618060699933`), then a health check of
`forest.development.understory.sh` and `registry.api.forest.development.understory.sh`,
then `platform-prod` (`462774209206`) with the same digests, `eu-west-1`.
**A dev deploy or health check that fails stops prod from being touched.**
The jobs live in [`.github/workflows/ci.yaml`](.github/workflows/ci.yaml) and
[`deploy-ecs.yml`](.github/workflows/deploy-ecs.yml); deploys wait for both
image builds, so the two services never roll onto mismatched images, and for the
forest and forage test jobs: a red run stops the deploy, a skipped one passes.

**Each run deploys only the images it built.** A service the run did not
rebuild stays as it is, and only `main` deploys, including a manual `ci` run
with `deploy` ticked, which rebuilds and deploys both. Under the per-service
deploy lock, a commit is skipped when a later `main` commit changed that
service (`apps/<service>/` or `ci.yaml`): that commit's own run deploys it.
Two cases leave the newest commit undeployed until a rerun or a manual run:
its own run fails, or, while a third deploy of the service is running,
an older run's deploy queues after it and GitHub cancels it (a concurrency
group holds one pending job).
A change to `deploy-ecs.yml` alone builds nothing, so it takes effect with
the next build.

For server-side status and latency in Dash0, see the [RPC telemetry reference](apps/forest/docs/docs/reference/rpc-telemetry.md).

Every prod deploy deploys the same digest to dev first. dev was manual until
DATA-668 and drifted far enough that tightening a health check against a prod-verified image
took dev out of rotation — the images were simply older there.

```sh
aws ecs update-service \
  --cluster infrastructure-platform \
  --service forest \
  --force-new-deployment \
  --region eu-west-1
aws ecs wait services-stable \
  --cluster infrastructure-platform \
  --services forest \
  --region eu-west-1
```

The task definitions pin `:latest`, so nothing registers a new task definition
— which is why the deploy identity needs neither `ecs:RegisterTaskDefinition`
nor `iam:PassRole`.

### Credentials

CI authenticates as the `platform-deployment` IAM user, whose *only* permission
is `sts:AssumeRole` on the `ecs-deployer` role. That role is scoped to
`ecs:UpdateService` / `DescribeServices` / `ListTasks` / `DescribeTasks` on the
`infrastructure-platform` cluster's services and nothing else. Both are defined
in [`infrastructure-platform/ecs-deploy.tf`](https://github.com/understory-io/infrastructure-platform/blob/dev/ecs-deploy.tf),
mirroring `infrastructure-data`.

| Name | Kind | Source |
|---|---|---|
| `HB_GITHUB_SSH_KEY` | secret (org) | Existing deploy key for private Rust git deps during the Docker build |
| `PLATFORM_DEPLOYMENT_AWS_ACCESS_KEY_ID` | secret | `production/ecs-deployer/credentials` in platform-**prod** Secrets Manager |
| `PLATFORM_DEPLOYMENT_AWS_SECRET_ACCESS_KEY` | secret | same secret, `aws_secret_access_key` field |
| `PLATFORM_DEPLOYMENT_ROLE_ARN` | variable | `arn:aws:iam::462774209206:role/ecs-deployer` |
| `PLATFORM_DEV_DEPLOYMENT_AWS_ACCESS_KEY_ID` | secret | `development/ecs-deployer/credentials` in platform-**dev** Secrets Manager |
| `PLATFORM_DEV_DEPLOYMENT_AWS_SECRET_ACCESS_KEY` | secret | same secret, `aws_secret_access_key` field |
| `PLATFORM_DEV_DEPLOYMENT_ROLE_ARN` | variable | `arn:aws:iam::618060699933:role/ecs-deployer` |

The prod pair is unprefixed because it predates the dev one. The workflow passes
secret *names* through the matrix rather than renaming live credentials.

Populate them only after the `infrastructure-platform` apply lands. Read the
values straight out of Secrets Manager and pipe them in — never print, paste
into a PR comment, or commit them:

```sh
creds=$(aws secretsmanager get-secret-value \
  --profile understory-platform-prod --region eu-west-1 \
  --secret-id production/ecs-deployer/credentials \
  --query SecretString --output text)

jq -r .aws_access_key_id     <<<"$creds" | gh secret set PLATFORM_DEPLOYMENT_AWS_ACCESS_KEY_ID     --repo understory-io/forest
jq -r .aws_secret_access_key <<<"$creds" | gh secret set PLATFORM_DEPLOYMENT_AWS_SECRET_ACCESS_KEY --repo understory-io/forest
jq -r .role_arn              <<<"$creds" | gh variable set PLATFORM_DEPLOYMENT_ROLE_ARN            --repo understory-io/forest
unset creds
```

Rotating is the same three commands after a `terraform taint
aws_iam_access_key.ecs_deployer` + apply.

Swap `--profile understory-platform-prod` / `production/…` for
`understory-platform-dev` / `development/…` and the `PLATFORM_DEV_` names to
rotate the dev pair.
