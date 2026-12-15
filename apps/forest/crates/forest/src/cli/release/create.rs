use std::env;

use anyhow::Context;

use crate::{state::State, user_state::UserStateLoaderState};

use super::{
    annotate::{self, AnnotateParams, git_output},
    commit::CommitCommand,
    prepare::{PrepareCommand, Scope},
};

#[derive(clap::Parser)]
#[command(group = clap::ArgGroup::new("release_target").args(["environment", "destination"]).multiple(true))]
pub struct CreateCommand {
    /// Release to this environment directly, bypassing the project's triggers.
    /// Omit it to enable triggers, which may deploy through the whole pipeline, including prod.
    #[arg(long, short = 'e', alias = "env")]
    environment: Option<String>,

    /// Release title. Defaults to the latest git commit subject.
    #[arg(long)]
    title: Option<String>,

    /// Release description. Defaults to the git commit body (if any).
    #[arg(long)]
    description: Option<String>,

    /// Organisation name. Auto-detected from forest.cue if not specified.
    #[arg(long, short = 'o')]
    organisation: Option<String>,

    /// Project name. Auto-detected from forest.cue if not specified.
    #[arg(long, short = 'p')]
    project: Option<String>,

    /// Git commit SHA. Auto-detected from HEAD if not specified.
    #[arg(long = "commit-sha")]
    commit_sha: Option<String>,

    /// Git branch. Auto-detected from the current branch if not specified.
    #[arg(long = "commit-branch")]
    commit_branch: Option<String>,

    /// Git commit message. Auto-detected from HEAD if not specified.
    #[arg(long = "commit-message")]
    commit_message: Option<String>,

    /// Release version tag (e.g. v1.2.3).
    #[arg(long)]
    version: Option<String>,

    /// Repository URL. Auto-detected from git remote if not specified.
    #[arg(long = "repo-url")]
    repo_url: Option<String>,

    /// Arbitrary key=value metadata pairs.
    #[arg(long)]
    metadata: Vec<String>,

    /// Source username (only used by app tokens; ignored for user tokens).
    #[arg(long = "source-username")]
    source_username: Option<String>,

    /// Source email (only used by app tokens; ignored for user tokens).
    #[arg(long = "source-email")]
    source_email: Option<String>,

    /// Source type (e.g. "ci", "local"). Defaults to "local".
    #[arg(long = "source-type")]
    source_type: Option<String>,

    /// Work out the release author from the surrounding environment — the
    /// GitHub Actions event payload, `GITHUB_ACTOR`, then the commit itself —
    /// rather than from whoever is signed in locally.
    ///
    /// Fills in `--source-username` / `--source-email` when they were not
    /// given; never overrides them.
    #[arg(long)]
    detect: bool,

    /// CI run URL.
    #[arg(long = "run-url")]
    run_url: Option<String>,

    /// Web URL context for the release.
    #[arg(long = "context-web")]
    context_web: Option<String>,

    /// Pull request reference.
    #[arg(long = "context-pr")]
    context_pr: Option<String>,

    /// Path to the spec file (e.g. forest.cue). Auto-detected from cwd if not specified.
    #[arg(long = "spec-file")]
    spec_file: Option<String>,

    /// Skip uploading the spec file even if one is found.
    #[arg(long = "no-spec")]
    no_spec: bool,

    /// Additional files to include as attachments. Can be specified multiple times.
    #[arg(long = "include-file")]
    include_files: Vec<String>,

    /// Release to these destinations directly, bypassing the project's triggers.
    #[arg(long, short = 'd')]
    destination: Option<Vec<String>>,

    /// Override config values for this release. Format:
    /// `org/component.key=value` for a component's config, or
    /// `config.key=value` for the deployment config block a generic
    /// destination receives.
    /// Example: --set config.image_tag=main-601f507
    #[arg(long = "set", value_name = "KEY=VALUE")]
    overrides: Vec<String>,

    /// Skip waiting for the release to complete.
    #[arg(long, requires = "release_target")]
    no_wait: bool,

    /// Skip health monitoring after release.
    #[arg(long, requires = "release_target")]
    no_health: bool,

    /// Force release: cancel queued releases and jump to front of queue.
    #[arg(long, requires = "release_target")]
    force: bool,

    /// Use the project's release pipeline instead of deploying directly.
    #[arg(long, requires = "release_target")]
    pipeline: bool,

    /// Enable triggers instead of a direct release, even when a target is given.
    /// Matching triggers may deploy through the whole pipeline, including prod.
    #[arg(long = "skip-commit")]
    skip_commit: bool,
}

#[derive(Debug, PartialEq, Eq)]
enum Plan {
    AnnotateForTriggers,
    Release,
}

impl CreateCommand {
    fn preparation(&self) -> PrepareCommand {
        let scope = match &self.environment {
            Some(env) if !self.skip_commit && !self.pipeline && self.destination.is_none() => {
                Scope::Direct(env.clone())
            }
            _ => Scope::Unbounded,
        };
        PrepareCommand {
            native: None,
            environment: None,
            adoption: None,
            scope,
            overrides: self.overrides.clone(),
        }
    }

    fn plan(&self) -> Plan {
        let has_target = self.environment.is_some() || self.destination.is_some();
        if has_target && !self.skip_commit {
            Plan::Release
        } else {
            Plan::AnnotateForTriggers
        }
    }
}

impl CreateCommand {
    pub async fn execute(&self, state: &State) -> anyhow::Result<()> {
        let (detected_org, detected_project) = super::detect::project(state).await;

        let organisation = self.organisation.clone().or(detected_org).context(
            "organisation not found: set project.organisation in forest.cue or pass --organisation",
        )?;

        let project_name =
            self.project.clone().or(detected_project).context(
                "project name not found: set project.name in forest.cue or pass --project",
            )?;

        let ci = CiInfo::detect();
        let git = GitInfo::detect().await;

        if self.detect {
            tracing::debug!(
                source_type = ?ci.source_type,
                "detecting release context from environment"
            );
        }

        if git.dirty {
            tracing::warn!(
                "git working tree is dirty — the reported commit SHA will be suffixed with '-dirty'"
            );
        }

        let commit_sha = self
            .commit_sha
            .clone()
            .or(ci.sha.clone())
            .or(git.sha.clone())
            .context("commit sha not found: set CI env vars, run in a git repository, or pass --commit-sha")?;

        let commit_branch = self
            .commit_branch
            .clone()
            .or(ci.branch.clone())
            .or(git.branch.clone());
        let commit_message = self
            .commit_message
            .clone()
            .or(ci.message.clone())
            .or(git.message.clone());
        let repo_url = self
            .repo_url
            .clone()
            .or(ci.repo_url.clone())
            .or(git.remote_url.clone());

        let title = self.title.clone().or(ci.title.clone()).unwrap_or_else(|| {
            git.subject
                .clone()
                .unwrap_or_else(|| match &self.environment {
                    Some(env) => format!("release to {env}"),
                    None => format!("annotate {project_name}"),
                })
        });
        let description = self
            .description
            .clone()
            .or(ci.description.clone())
            .or(git.body.clone());

        let source_type = self
            .source_type
            .clone()
            .or(ci.source_type.clone())
            .or(Some("local".to_string()));
        let run_url = self.run_url.clone().or(ci.run_url.clone());
        let context_web = self.context_web.clone().or(ci.context_web.clone());
        let context_pr = self.context_pr.clone().or(ci.context_pr.clone());
        let version = self.version.clone().or(ci.version.clone());

        let (source_username, source_email) = if self.detect {
            (
                self.source_username.clone().or(ci.author_name.clone()),
                self.source_email.clone().or(ci.author_email.clone()),
            )
        } else {
            let (auth_username, auth_email) = detect_author(state).await;

            (
                self.source_username
                    .clone()
                    .or(auth_username)
                    .or(git.author_name.clone()),
                self.source_email
                    .clone()
                    .or(auth_email)
                    .or(git.author_email.clone()),
            )
        };

        let plan = self.plan();
        let total_steps = if plan == Plan::Release { 3 } else { 2 };

        tracing::info!("step 1/{total_steps}: prepare");
        self.preparation().execute(state).await.context("prepare")?;

        tracing::info!("step 2/{total_steps}: annotate");

        let mut metadata = self.metadata.clone();
        for (i, kv) in self.overrides.iter().enumerate() {
            metadata.push(format!("override.{i}={kv}"));
        }

        let annotated = annotate::annotate(
            state,
            &AnnotateParams {
                metadata,
                source_username,
                source_email,
                context_title: title,
                context_description: description,
                context_web,
                organisation: organisation.clone(),
                project_name,
                commit_sha: Some(commit_sha),
                commit_branch,
                source_type,
                run_url,
                context_pr,
                commit_message,
                version,
                repo_url,
                detect: self.detect,
                spec_file: self.spec_file.clone(),
                no_spec: self.no_spec,
                include_files: self.include_files.clone(),
                native_zip: Vec::new(),
                annotation_only: plan == Plan::Release,
            },
        )
        .await
        .context("annotate")?;

        let slug = annotated.slug;
        eprintln!("published artifact: {slug}");

        if plan == Plan::AnnotateForTriggers {
            eprintln!(
                "annotation published with triggers enabled; matching triggers may deploy, including prod. \
                 Inspect the outcome with `forest release show {slug}`."
            );
            return Ok(());
        }

        tracing::info!("step 3/3: release");
        let commit = CommitCommand {
            slug: Some(slug),
            organisation: Some(organisation),
            environment: self.environment.clone(),
            destination: self.destination.clone(),
            no_wait: self.no_wait,
            no_health: self.no_health,
            force: self.force,
            pipeline: self.pipeline,
            ..Default::default()
        };
        commit.execute(state).await.context("release")?;

        Ok(())
    }
}

async fn detect_author(state: &State) -> (Option<String>, Option<String>) {
    match state.user_state().get_state().await {
        Ok(Some(user)) => {
            let email = user.emails.into_iter().next();
            (Some(user.username), email)
        }
        Ok(None) => {
            tracing::debug!("no local auth state found, skipping author auto-detection");
            (None, None)
        }
        Err(e) => {
            tracing::debug!("could not read auth state for author detection: {e:#}");
            (None, None)
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct CiInfo {
    source_type: Option<String>,
    sha: Option<String>,
    branch: Option<String>,
    message: Option<String>,
    title: Option<String>,
    description: Option<String>,
    repo_url: Option<String>,
    run_url: Option<String>,
    context_web: Option<String>,
    context_pr: Option<String>,
    version: Option<String>,
    author_name: Option<String>,
    author_email: Option<String>,
}

impl CiInfo {
    fn detect() -> Self {
        Self::detect_with(|key| env::var(key).ok())
    }

    fn detect_with<F>(get: F) -> Self
    where
        F: Fn(&str) -> Option<String>,
    {
        Self::detect_woodpecker(&get)
            .or_else(|| Self::detect_drone(&get))
            .or_else(|| Self::detect_github_actions(&get))
            .unwrap_or_default()
    }

    fn detect_woodpecker<F>(get: &F) -> Option<Self>
    where
        F: Fn(&str) -> Option<String>,
    {
        if env_value(get, "CI_SYSTEM_NAME").as_deref() != Some("woodpecker")
            && env_value(get, "WOODPECKER").is_none()
            && env_value(get, "CI_PIPELINE_URL").is_none()
        {
            return None;
        }

        let sha = env_value(get, "CI_COMMIT_SHA");
        let branch = env_value(get, "CI_COMMIT_SOURCE_BRANCH")
            .or_else(|| env_value(get, "CI_COMMIT_BRANCH"));
        let message = env_value(get, "CI_COMMIT_MESSAGE");
        let (title, body) = split_message(message.as_deref());
        let repo_url = env_value(get, "CI_REPO_URL")
            .or_else(|| env_value(get, "CI_REPO_CLONE_URL"))
            .or_else(|| env_value(get, "CI_REPO_LINK"));
        let repo_link = env_value(get, "CI_REPO_LINK").or_else(|| repo_url.clone());
        let run_url = env_value(get, "CI_PIPELINE_URL");
        let context_pr = pull_request_url(
            repo_link.as_deref(),
            env_value(get, "CI_COMMIT_PULL_REQUEST").as_deref(),
            "pulls",
        );

        Some(Self {
            source_type: Some("woodpecker".to_string()),
            description: body.or_else(|| ci_description(branch.as_deref(), sha.as_deref())),
            context_web: run_url.clone(),
            run_url,
            context_pr,
            version: sha.clone(),
            author_name: env_value(get, "CI_COMMIT_AUTHOR"),
            author_email: env_value(get, "CI_COMMIT_AUTHOR_EMAIL"),
            sha,
            branch,
            message,
            title,
            repo_url,
        })
    }

    fn detect_drone<F>(get: &F) -> Option<Self>
    where
        F: Fn(&str) -> Option<String>,
    {
        if env_value(get, "DRONE").is_none() && env_value(get, "DRONE_BUILD_LINK").is_none() {
            return None;
        }

        let sha = env_value(get, "DRONE_COMMIT_SHA");
        let branch = env_value(get, "DRONE_SOURCE_BRANCH")
            .or_else(|| env_value(get, "DRONE_TARGET_BRANCH"))
            .or_else(|| env_value(get, "DRONE_BRANCH"));
        let message = env_value(get, "DRONE_COMMIT_MESSAGE");
        let (title, body) = split_message(message.as_deref());
        let repo_url =
            env_value(get, "DRONE_REMOTE_URL").or_else(|| env_value(get, "DRONE_REPO_LINK"));
        let repo_link = env_value(get, "DRONE_REPO_LINK").or_else(|| repo_url.clone());
        let run_url = env_value(get, "DRONE_BUILD_LINK");
        let context_pr = pull_request_url(
            repo_link.as_deref(),
            env_value(get, "DRONE_PULL_REQUEST").as_deref(),
            "pulls",
        );

        Some(Self {
            source_type: Some("drone".to_string()),
            description: body.or_else(|| ci_description(branch.as_deref(), sha.as_deref())),
            context_web: run_url.clone(),
            run_url,
            context_pr,
            version: sha.clone(),
            author_name: env_value(get, "DRONE_COMMIT_AUTHOR"),
            author_email: env_value(get, "DRONE_COMMIT_AUTHOR_EMAIL"),
            sha,
            branch,
            message,
            title,
            repo_url,
        })
    }

    fn detect_github_actions<F>(get: &F) -> Option<Self>
    where
        F: Fn(&str) -> Option<String>,
    {
        if env_value(get, "GITHUB_ACTIONS").is_none() {
            return None;
        }

        let sha = env_value(get, "GITHUB_SHA");
        let branch =
            env_value(get, "GITHUB_HEAD_REF").or_else(|| env_value(get, "GITHUB_REF_NAME"));
        let server =
            env_value(get, "GITHUB_SERVER_URL").unwrap_or_else(|| "https://github.com".to_string());
        let repo = env_value(get, "GITHUB_REPOSITORY");
        let repo_url = repo.as_ref().map(|repo| format!("{server}/{repo}"));
        let run_url = match (repo.as_ref(), env_value(get, "GITHUB_RUN_ID")) {
            (Some(repo), Some(run_id)) => Some(format!("{server}/{repo}/actions/runs/{run_id}")),
            _ => None,
        };
        let context_pr = pull_request_url(
            repo_url.as_deref(),
            env_value(get, "GITHUB_REF_NAME").as_deref(),
            "pull",
        );

        Some(Self {
            source_type: Some("github_actions".to_string()),
            description: ci_description(branch.as_deref(), sha.as_deref()),
            context_web: run_url.clone(),
            run_url,
            context_pr,
            version: sha.clone(),
            sha,
            branch,
            repo_url,
            ..Default::default()
        })
    }
}

fn env_value<F>(get: &F, key: &str) -> Option<String>
where
    F: Fn(&str) -> Option<String>,
{
    get(key)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn split_message(message: Option<&str>) -> (Option<String>, Option<String>) {
    let Some(msg) = message else {
        return (None, None);
    };

    let trimmed = msg.trim();
    if trimmed.is_empty() {
        return (None, None);
    }

    match trimmed.split_once('\n') {
        Some((subject, rest)) => {
            let rest = rest.trim();
            (
                Some(subject.trim().to_string()),
                if rest.is_empty() {
                    None
                } else {
                    Some(rest.to_string())
                },
            )
        }
        None => (Some(trimmed.to_string()), None),
    }
}

fn ci_description(branch: Option<&str>, sha: Option<&str>) -> Option<String> {
    match (branch, sha) {
        (Some(branch), Some(sha)) => Some(format!("Branch: {branch}. Commit: {sha}")),
        (Some(branch), None) => Some(format!("Branch: {branch}")),
        (None, Some(sha)) => Some(format!("Commit: {sha}")),
        (None, None) => None,
    }
}

fn pull_request_url(repo_url: Option<&str>, number: Option<&str>, segment: &str) -> Option<String> {
    let repo_url = repo_url?.trim_end_matches(".git").trim_end_matches('/');
    let number = number?.trim().split('/').next().unwrap_or_default();

    if number.is_empty() || number == "0" || !number.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }

    Some(format!("{repo_url}/{segment}/{number}"))
}

struct GitInfo {
    sha: Option<String>,
    branch: Option<String>,
    message: Option<String>,
    subject: Option<String>,
    body: Option<String>,
    remote_url: Option<String>,
    dirty: bool,
    author_name: Option<String>,
    author_email: Option<String>,
}

impl GitInfo {
    async fn detect() -> Self {
        let (sha, branch, message, remote_url, dirty, author_name, author_email) = tokio::join!(
            git_output(&["rev-parse", "HEAD"]),
            git_output(&["branch", "--show-current"]),
            git_output(&["log", "-1", "--format=%B"]),
            git_output(&["remote", "get-url", "origin"]),
            git_is_dirty(),
            git_output(&["config", "user.name"]),
            git_output(&["config", "user.email"]),
        );

        let (subject, body) = split_message(message.as_deref());

        let sha = match (sha, dirty) {
            (Some(s), true) => Some(format!("{s}-dirty")),
            (sha, _) => sha,
        };

        Self {
            sha,
            branch,
            message: message.map(|m| m.trim().to_string()),
            subject,
            body,
            remote_url,
            dirty,
            author_name,
            author_email,
        }
    }
}

async fn git_is_dirty() -> bool {
    git_output(&["status", "--porcelain"])
        .await
        .is_some_and(|s| !s.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn detect(vars: &[(&str, &str)]) -> CiInfo {
        let vars: HashMap<&str, &str> = vars.iter().copied().collect();
        CiInfo::detect_with(|key| vars.get(key).map(|value| (*value).to_string()))
    }

    fn parse(args: &[&str]) -> Result<CreateCommand, clap::Error> {
        use clap::Parser;
        CreateCommand::try_parse_from(std::iter::once("create").chain(args.iter().copied()))
    }

    #[test]
    fn a_component_can_be_the_only_ordinary_route_but_cannot_mask_a_native_target() {
        use crate::models::{Dependencies, Dependency, DependencyType};
        use clap::Parser;

        let deps = Dependencies {
            dependencies: vec![Dependency {
                organisation: "org".into(),
                name: "service".into(),
                dependency_type: DependencyType::Local("./service".into()),
            }],
        };
        let project = serde_json::from_value(serde_json::json!({
            "project":{"env":{"infra":{
                "config":{"terraform":{"root":"."}},
                "destinations":[{"type":"forest/terraform@1","destination":"^data$"}]
            }}},
            "org":{"service":{"env":{
                "apps":{"destinations":[{"type":"forest/terraform@1","destination":"^web$"}]},
                "infra":{"destinations":[{"type":"forest/generic@1","destination":"^reports$"}]}
            }}}
        }))
        .unwrap();
        let prepare = PrepareCommand::try_parse_from(["prepare"]).unwrap();
        assert!(prepare.project_items(&project, &deps).unwrap().is_empty());
        let direct = |env| {
            parse(&["-e", env])
                .unwrap()
                .preparation()
                .project_items(&project, &deps)
        };
        assert!(direct("apps").unwrap().is_empty());
        assert!(direct("infra").is_err());
        assert!(direct("missing").is_err());
    }

    #[test]
    fn only_a_direct_non_native_environment_can_release_from_a_mixed_project() {
        use clap::Parser;
        let mut doc = serde_json::json!({"project":{
            "config":{"terraform":{"root":"."}},
            "env":{
                "apps":{"destinations":[{"type":"forest/generic@1","destination":"^web$"}]},
                "infra":{"destinations":[{"type":"forest/terraform@1","destination":"^data$"}]}
            }
        }});
        let project = serde_json::from_value(doc.clone()).unwrap();
        let prepare = PrepareCommand::try_parse_from(["prepare"]).unwrap();
        let deps = crate::models::Dependencies {
            dependencies: vec![],
        };
        let ordinary = prepare.project_items(&project, &deps).unwrap();
        assert_eq!(ordinary.len(), 1);
        assert!(ordinary[0].to_string().starts_with("apps/"));
        let direct = parse(&["-e", "apps"]).unwrap().preparation();
        assert_eq!(direct.project_items(&project, &deps).unwrap().len(), 1);
        for args in [
            &[][..],
            &["-e", "infra"],
            &["-e", "apps", "--pipeline"],
            &["-e", "apps", "--skip-commit"],
        ] {
            assert!(
                parse(args)
                    .unwrap()
                    .preparation()
                    .project_items(&project, &deps)
                    .is_err()
            );
        }
        let envs = doc["project"]["env"].as_object_mut().unwrap();
        let apps = envs.remove("apps").unwrap();
        assert!(
            prepare
                .project_items(&serde_json::from_value(doc.clone()).unwrap(), &deps)
                .is_err()
        );
        doc["project"]["env"] = serde_json::json!({"apps":apps});
        let legacy = serde_json::from_value(doc).unwrap();
        assert_eq!(
            parse(&[])
                .unwrap()
                .preparation()
                .project_items(&legacy, &deps)
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn without_a_target_it_annotates_for_the_triggers() {
        assert_eq!(parse(&[]).unwrap().plan(), Plan::AnnotateForTriggers);
    }

    #[test]
    fn an_environment_or_destination_releases_directly() {
        assert_eq!(parse(&["-e", "dev"]).unwrap().plan(), Plan::Release);
        assert_eq!(parse(&["-d", "dev/eu"]).unwrap().plan(), Plan::Release);
    }

    #[test]
    fn skip_commit_annotates_for_the_triggers_even_with_an_environment() {
        assert_eq!(
            parse(&["-e", "dev", "--skip-commit"]).unwrap().plan(),
            Plan::AnnotateForTriggers
        );
    }

    #[test]
    fn release_only_flags_require_a_target() {
        for flag in ["--pipeline", "--force", "--no-wait", "--no-health"] {
            assert!(parse(&[flag]).is_err(), "{flag} accepted without a target");
            assert!(
                parse(&["-e", "dev", flag]).is_ok(),
                "{flag} refused with -e"
            );
        }
    }

    #[test]
    fn detects_woodpecker_release_context() {
        let ci = detect(&[
            ("CI_SYSTEM_NAME", "woodpecker"),
            ("CI_COMMIT_SHA", "abc123"),
            ("CI_COMMIT_BRANCH", "main"),
            ("CI_COMMIT_MESSAGE", "ship it\n\nbody"),
            ("CI_REPO_URL", "https://git.kjuulh.io/kjuulh/app.git"),
            ("CI_REPO_LINK", "https://git.kjuulh.io/kjuulh/app"),
            (
                "CI_PIPELINE_URL",
                "https://ci.git.kjuulh.io/repos/1/pipeline/2",
            ),
            ("CI_COMMIT_PULL_REQUEST", "17"),
            ("CI_COMMIT_AUTHOR", "Kasper"),
            ("CI_COMMIT_AUTHOR_EMAIL", "kasper@example.com"),
        ]);

        assert_eq!(ci.source_type.as_deref(), Some("woodpecker"));
        assert_eq!(ci.sha.as_deref(), Some("abc123"));
        assert_eq!(ci.branch.as_deref(), Some("main"));
        assert_eq!(ci.title.as_deref(), Some("ship it"));
        assert_eq!(ci.description.as_deref(), Some("body"));
        assert_eq!(ci.version.as_deref(), Some("abc123"));
        assert_eq!(
            ci.context_web.as_deref(),
            Some("https://ci.git.kjuulh.io/repos/1/pipeline/2")
        );
        assert_eq!(
            ci.context_pr.as_deref(),
            Some("https://git.kjuulh.io/kjuulh/app/pulls/17")
        );
        assert_eq!(ci.author_name.as_deref(), Some("Kasper"));
        assert_eq!(ci.author_email.as_deref(), Some("kasper@example.com"));
    }

    #[test]
    fn detects_drone_release_context() {
        let ci = detect(&[
            ("DRONE", "true"),
            ("DRONE_COMMIT_SHA", "def456"),
            ("DRONE_BRANCH", "main"),
            ("DRONE_COMMIT_MESSAGE", "deploy"),
            ("DRONE_REMOTE_URL", "https://git.kjuulh.io/kjuulh/app.git"),
            ("DRONE_REPO_LINK", "https://git.kjuulh.io/kjuulh/app"),
            ("DRONE_BUILD_LINK", "https://drone.example.com/kjuulh/app/3"),
            ("DRONE_PULL_REQUEST", "0"),
        ]);

        assert_eq!(ci.source_type.as_deref(), Some("drone"));
        assert_eq!(ci.sha.as_deref(), Some("def456"));
        assert_eq!(ci.branch.as_deref(), Some("main"));
        assert_eq!(ci.title.as_deref(), Some("deploy"));
        assert_eq!(
            ci.description.as_deref(),
            Some("Branch: main. Commit: def456")
        );
        assert_eq!(
            ci.run_url.as_deref(),
            Some("https://drone.example.com/kjuulh/app/3")
        );
        assert_eq!(ci.context_pr, None);
    }

    #[test]
    fn detects_github_actions_release_context() {
        let ci = detect(&[
            ("GITHUB_ACTIONS", "true"),
            ("GITHUB_SHA", "fed789"),
            ("GITHUB_REF_NAME", "42/merge"),
            ("GITHUB_SERVER_URL", "https://github.com"),
            ("GITHUB_REPOSITORY", "kjuulh/app"),
            ("GITHUB_RUN_ID", "123"),
        ]);

        assert_eq!(ci.source_type.as_deref(), Some("github_actions"));
        assert_eq!(ci.sha.as_deref(), Some("fed789"));
        assert_eq!(ci.version.as_deref(), Some("fed789"));
        assert_eq!(ci.branch.as_deref(), Some("42/merge"));
        assert_eq!(
            ci.repo_url.as_deref(),
            Some("https://github.com/kjuulh/app")
        );
        assert_eq!(
            ci.run_url.as_deref(),
            Some("https://github.com/kjuulh/app/actions/runs/123")
        );
        assert_eq!(
            ci.context_pr.as_deref(),
            Some("https://github.com/kjuulh/app/pull/42")
        );
    }
}
