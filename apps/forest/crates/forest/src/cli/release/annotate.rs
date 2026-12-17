use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

use anyhow::{Context, ensure};
use forest_manifest::native_asset;
use serde::Serialize;
use tabled::Tabled;

use crate::{grpc::GrpcClientState, models::source::Source, state::State};

pub(crate) const DEPLOYMENT_DIR: &str = ".forest/deployment";
const PROPOSAL_SOURCE: &str = "github_pull_request";
const PR_NUMBER: &str = "forest_pr_number";

pub(super) async fn git_output(args: &[&str]) -> Option<String> {
    let output = tokio::process::Command::new("git")
        .args(args)
        .output()
        .await
        .ok()?;

    if !output.status.success() {
        return None;
    }

    let s = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if s.is_empty() { None } else { Some(s) }
}

pub(crate) fn deployment_files() -> anyhow::Result<Vec<PathBuf>> {
    deployment_files_in(Path::new(DEPLOYMENT_DIR))
}

fn deployment_files_in(root: &Path) -> anyhow::Result<Vec<PathBuf>> {
    if !root.exists() {
        tracing::debug!("{} does not exist — nothing to upload", root.display());
        return Ok(Vec::new());
    }

    for parent in root.ancestors().filter(|p| !p.as_os_str().is_empty()) {
        ensure!(
            !std::fs::symlink_metadata(parent)?.is_symlink(),
            "deployment root must not traverse symlinks"
        );
    }
    let mut files = Vec::new();
    for entry in walkdir::WalkDir::new(root).follow_root_links(false) {
        let entry = entry?;

        if !entry.metadata()?.is_file() {
            continue;
        }

        files.push(entry.path().to_path_buf());
    }

    Ok(files)
}

fn zip_pins(pins: &[String]) -> anyhow::Result<HashMap<&str, &str>> {
    let mut result = HashMap::new();
    for pin in pins {
        let (path, sha) = pin
            .rsplit_once('=')
            .context("expected --native-zip PATH=SHA256")?;
        ensure!(
            native_asset::deployment_zip(path).is_some()
                && sha.len() == 64
                && sha
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
                && result.insert(path, sha).is_none(),
            "expected one exact native deployment path and lowercase SHA-256 per ZIP"
        );
    }
    Ok(result)
}

async fn deployment_content(file: &Path, path: &str, pin: Option<&str>) -> anyhow::Result<String> {
    use sha2::{Digest, Sha256};
    use tokio::io::AsyncReadExt;

    let Some(expected) = pin else {
        if let Some(name) = native_asset::deployment_source(path)
            && !name.ends_with(".zip")
        {
            let data = tokio::fs::read(file)
                .await
                .context("read deployment file")?;
            return native_asset::encode_source(name, data).map_err(anyhow::Error::msg);
        }
        return tokio::fs::read_to_string(file)
            .await
            .context("failed to read template file");
    };
    let name = native_asset::deployment_zip(path).context("invalid native ZIP path")?;
    let metadata = tokio::fs::symlink_metadata(file).await?;
    ensure!(
        metadata.is_file() && metadata.len() <= native_asset::MAX_ZIP_BYTES as u64,
        "expected a regular native ZIP of at most 64 KiB"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        ensure!(metadata.permissions().mode() & 0o111 == 0, "executable ZIP");
    }
    let mut data = Vec::with_capacity(metadata.len() as usize);
    tokio::fs::File::open(file)
        .await?
        .take(native_asset::MAX_ZIP_BYTES as u64 + 1)
        .read_to_end(&mut data)
        .await?;
    ensure!(
        hex::encode(Sha256::digest(&data)) == expected,
        "native ZIP digest mismatch"
    );
    native_asset::encode_zip(name, &data).map_err(anyhow::Error::msg)
}

#[derive(clap::Parser)]
pub struct AnnotateCommand {
    #[arg(long)]
    metadata: Vec<String>,

    /// Source username (only used by app tokens; ignored for user tokens)
    #[arg(long = "source-username")]
    source_username: Option<String>,

    /// Source email (only used by app tokens; ignored for user tokens)
    #[arg(long = "source-email")]
    source_email: Option<String>,

    #[arg(long = "context-title")]
    context_title: String,

    #[arg(long = "context-description")]
    context_description: Option<String>,

    #[arg(long = "context-web")]
    context_web: Option<String>,

    /// Organisation name. Auto-detected from the forest.cue in the working
    /// directory if not specified.
    #[arg(long, short = 'o')]
    organisation: Option<String>,

    /// Project name. Auto-detected from the forest.cue in the working
    /// directory if not specified. `--project` is accepted too, matching
    /// `forest release create`.
    #[arg(long = "project-name", short = 'p', alias = "project")]
    project_name: Option<String>,

    #[arg(long = "commit-sha")]
    commit_sha: Option<String>,

    #[arg(long = "commit-branch")]
    commit_branch: Option<String>,

    #[arg(long = "source-type")]
    source_type: Option<String>,

    /// Upload a plan-only proposal. With --detect, use the GitHub pull request context if present.
    #[arg(long, conflicts_with = "source_type")]
    proposal: bool,

    #[arg(long = "run-url")]
    run_url: Option<String>,

    /// Pull request URL (or positive number for a proposal).
    #[arg(long = "context-pr")]
    context_pr: Option<String>,

    #[arg(long = "commit-message")]
    commit_message: Option<String>,

    #[arg(long)]
    version: Option<String>,

    #[arg(long = "repo-url")]
    repo_url: Option<String>,

    /// Path to the spec file (e.g. forest.cue). Auto-detected from cwd if not specified.
    #[arg(long = "spec-file")]
    spec_file: Option<String>,

    /// Skip uploading the spec file even if one is found.
    #[arg(long = "no-spec")]
    no_spec: bool,

    /// Additional files to include as attachments. Can be specified multiple times.
    #[arg(long = "include-file")]
    include_files: Vec<String>,

    /// Upload a pinned ZIP in a staged native deployment. PATH is relative to .forest/deployment.
    #[arg(long, requires = "annotation_only", value_name = "PATH=SHA256")]
    native_zip: Vec<String>,

    /// Skip automatic trigger evaluation (no auto-release from policies).
    #[arg(long = "annotation-only")]
    annotation_only: bool,

    /// Work out the release author from the surrounding environment — the
    /// GitHub Actions event payload, `GITHUB_ACTOR`, then the commit itself.
    ///
    /// Fills in `--source-username` / `--source-email` when they were not
    /// given; never overrides them. Intended for CI, where the annotation is
    /// authenticated by a shared token whose owner is not the person who wrote
    /// the change.
    #[arg(long)]
    detect: bool,
}

impl AnnotateCommand {
    pub async fn execute(&self, state: &State) -> anyhow::Result<()> {
        let (organisation, project_name) = match (
            self.organisation.clone(),
            self.project_name.clone(),
        ) {
            (Some(org), Some(project)) => (org, project),
            (org, project) => {
                let (detected_org, detected_project) = super::detect::project(state).await;

                let organisation = org.or(detected_org).context(
                        "organisation not found: set project.organisation in forest.cue or pass --organisation",
                    )?;
                let project_name = project.or(detected_project).context(
                    "project name not found: set project.name in forest.cue or pass --project-name",
                )?;

                (organisation, project_name)
            }
        };

        sync_project_metadata(state, &organisation, &project_name).await;

        let source_type = if self.proposal {
            Some(PROPOSAL_SOURCE.into())
        } else {
            self.source_type.clone()
        };
        let proposed = source_type.as_deref() == Some(PROPOSAL_SOURCE);
        let annotated = annotate(
            state,
            &AnnotateParams {
                metadata: self.metadata.clone(),
                source_username: self.source_username.clone(),
                source_email: self.source_email.clone(),
                context_title: self.context_title.clone(),
                context_description: self.context_description.clone(),
                context_web: self.context_web.clone(),
                organisation,
                project_name,
                commit_sha: self.commit_sha.clone(),
                commit_branch: self.commit_branch.clone(),
                source_type,
                run_url: self.run_url.clone(),
                context_pr: self.context_pr.clone(),
                commit_message: self.commit_message.clone(),
                version: self.version.clone(),
                repo_url: self.repo_url.clone(),
                spec_file: self.spec_file.clone(),
                no_spec: self.no_spec,
                include_files: self.include_files.clone(),
                native_zip: self.native_zip.clone(),
                annotation_only: self.annotation_only,
                detect: self.detect,
            },
        )
        .await?;

        let slug = annotated.slug.clone();
        print!(
            "{}",
            crate::cli::output::render(&state.config.format, &[annotated])
        );

        eprintln!();
        if proposed {
            eprintln!("$ forest release show {slug}");
        } else {
            eprintln!("$ forest release {slug} --destination <prod/k8s/eu-west-1/001>");
        }

        Ok(())
    }
}

/// Pushes `project.metadata` from forest.cue before the release exists, so
/// presets (organisation rule sets select projects by tag) are in place when
/// the release's triggers are matched. Best effort: a release never fails
/// because its metadata could not be synced.
async fn sync_project_metadata(state: &State, organisation: &str, project: &str) {
    let Ok(current_dir) = std::env::current_dir() else {
        return;
    };
    if !current_dir.join("forest.cue").exists() {
        return;
    }
    let doc = match crate::cli::components::publish::export_forest_cue(&current_dir).await {
        Ok(doc) => doc,
        Err(e) => {
            tracing::debug!("not syncing project metadata: {e:#}");
            return;
        }
    };
    let manifest = doc.get("project");
    if manifest
        .and_then(|p| p.get("name"))
        .and_then(|v| v.as_str())
        != Some(project)
    {
        return;
    }
    let Some(metadata) = manifest.and_then(|p| p.get("metadata")) else {
        return;
    };
    let metadata = crate::cli::components::publish::extract_project_metadata(metadata);
    if let Err(e) = state
        .grpc_client()
        .update_project(organisation, project, None, None, Some(metadata))
        .await
    {
        eprintln!("warning: project metadata from forest.cue was not synced: {e:#}");
    }
}

pub struct AnnotateParams {
    pub metadata: Vec<String>,
    pub source_username: Option<String>,
    pub source_email: Option<String>,
    pub context_title: String,
    pub context_description: Option<String>,
    pub context_web: Option<String>,
    pub organisation: String,
    pub project_name: String,
    pub commit_sha: Option<String>,
    pub commit_branch: Option<String>,
    pub source_type: Option<String>,
    pub run_url: Option<String>,
    pub context_pr: Option<String>,
    pub commit_message: Option<String>,
    pub version: Option<String>,
    pub repo_url: Option<String>,
    pub spec_file: Option<String>,
    pub no_spec: bool,
    pub include_files: Vec<String>,
    pub native_zip: Vec<String>,
    pub annotation_only: bool,
    pub detect: bool,
}

#[derive(Tabled, Serialize)]
pub struct AnnotatedRelease {
    pub slug: String,

    #[tabled(rename = "artifact id")]
    pub artifact_id: String,
}

fn pr_number(value: &str) -> Option<std::num::NonZeroU64> {
    let value = value.trim().trim_end_matches('/');
    let number = value
        .rsplit_once("/pull/")
        .map_or(value, |(_, number)| number);
    number.parse().ok()
}

struct GitHubPullRequest<'a> {
    number: std::num::NonZeroU64,
    url: Option<&'a str>,
    branch: Option<&'a str>,
    repo_url: Option<&'a str>,
}

impl<'a> GitHubPullRequest<'a> {
    fn from_event(event: &'a serde_json::Value) -> Option<Self> {
        let pr = event.get("pull_request")?.as_object()?;
        let number = pr
            .get("number")
            .or_else(|| event.get("number"))?
            .as_u64()?
            .try_into()
            .ok()?;
        let base = pr.get("base");
        Some(Self {
            number,
            url: pr.get("html_url").and_then(serde_json::Value::as_str),
            branch: base
                .and_then(|base| base.get("ref"))
                .and_then(serde_json::Value::as_str),
            repo_url: base
                .and_then(|base| base.pointer("/repo/html_url"))
                .and_then(serde_json::Value::as_str),
        })
    }
}

pub async fn annotate(state: &State, params: &AnnotateParams) -> anyhow::Result<AnnotatedRelease> {
    let proposed = params.source_type.as_deref() == Some(PROPOSAL_SOURCE);
    let explicit_pr_number = if proposed {
        params
            .context_pr
            .as_deref()
            .map(|value| {
                pr_number(value)
                    .context("--context-pr must be a GitHub pull request URL or a positive number")
            })
            .transpose()?
    } else {
        None
    };
    let event = if params.detect {
        super::detect::github_event().await
    } else {
        None
    };
    let pr = if proposed {
        event.as_ref().and_then(GitHubPullRequest::from_event)
    } else {
        None
    };

    let grpc = state.grpc_client();
    ensure!(
        params.native_zip.is_empty() || params.annotation_only,
        "native ZIP requires --annotation-only"
    );
    let mut pins = zip_pins(&params.native_zip)?;
    let files = deployment_files()?;
    let mut source_codec = false;

    let upload_handle = grpc
        .begin_artifact_upload()
        .await
        .context("begin artifact upload")?;

    for file in files {
        let artifact_file = file.strip_prefix(DEPLOYMENT_DIR)?;

        let file_path = artifact_file
            .to_str()
            .context("non-UTF-8 deployment path")?;
        let file_content = deployment_content(&file, file_path, pins.remove(file_path)).await?;
        source_codec |= native_asset::is_encoded_binary(&file_content)
            && native_asset::deployment_source(file_path).is_some();
        tracing::info!("uploading file: {}", file_path);
        grpc.upload_artifact_file(
            &upload_handle,
            file_path,
            &file_content,
            "",
            "",
            "deployment",
        )
        .await
        .context("upload file")?;
    }

    ensure!(pins.is_empty(), "missing pinned native ZIP");

    if !params.no_spec {
        let spec_path = if let Some(ref spec) = params.spec_file {
            let p = std::path::PathBuf::from(spec);
            if p.exists() {
                Some(p)
            } else {
                anyhow::bail!("specified spec file does not exist: {}", spec);
            }
        } else {
            ["forest.cue", "forest.toml", "forest.ncl", "forest.yaml"]
                .iter()
                .map(std::path::PathBuf::from)
                .find(|p| p.exists())
        };

        if let Some(spec_path) = spec_path {
            let file_name = spec_path
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| "forest.cue".to_string());
            let file_content = tokio::fs::read_to_string(&spec_path)
                .await
                .context(format!("failed to read spec file: {}", spec_path.display()))?;

            tracing::info!("uploading spec file: {}", file_name);
            grpc.upload_artifact_file(&upload_handle, &file_name, &file_content, "", "", "spec")
                .await
                .context("upload spec file")?;
        } else {
            tracing::debug!("no spec file found, skipping spec upload");
        }
    }

    for include_path_str in &params.include_files {
        let include_path = std::path::PathBuf::from(include_path_str);
        if !include_path.exists() {
            anyhow::bail!("include file does not exist: {}", include_path_str);
        }

        let file_name = include_path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| include_path_str.clone());
        let file_content = tokio::fs::read_to_string(&include_path)
            .await
            .context(format!(
                "failed to read include file: {}",
                include_path.display()
            ))?;

        tracing::info!("uploading attachment: {}", file_name);
        grpc.upload_artifact_file(
            &upload_handle,
            &file_name,
            &file_content,
            "",
            "",
            "attachment",
        )
        .await
        .context(format!("upload include file: {}", include_path_str))?;
    }

    let artifact_id = grpc
        .commit_artifact_upload(upload_handle)
        .await
        .context("commit artifact upload")?;

    let mut metadata = params
        .metadata
        .iter()
        .map(|m| {
            m.split_once("=")
                .map(|(k, v)| (k.to_string(), v.to_string()))
        })
        .collect::<Option<HashMap<String, String>>>()
        .ok_or(anyhow::anyhow!("meta data item did not contain a '='"))?;
    if source_codec {
        metadata.insert(
            native_asset::SOURCE_CODEC_KEY.into(),
            native_asset::SOURCE_CODEC_V1.into(),
        );
    }

    if let Some(number) = explicit_pr_number.or_else(|| pr.as_ref().map(|pr| pr.number)) {
        metadata.insert(PR_NUMBER.into(), number.to_string());
    }

    let attribution = super::detect::resolve(
        state,
        params.source_username.clone(),
        params.source_email.clone(),
        params.detect,
        event.as_ref(),
    )
    .await;

    for (key, value) in attribution.metadata {
        metadata.entry(key).or_insert(value);
    }

    let source = Source {
        username: attribution.username,
        email: attribution.email,
        user_id: None,
        source_type: params.source_type.clone(),
        run_url: params.run_url.clone(),
    };
    let context = crate::models::context::ArtifactContext {
        title: params.context_title.clone(),
        description: params.context_description.clone(),
        web: params.context_web.clone(),
        pr: params
            .context_pr
            .clone()
            .or_else(|| pr.as_ref()?.url.map(str::to_owned)),
    };
    let project = crate::models::project::Project {
        organisation: params.organisation.clone(),
        project: params.project_name.clone(),
    };

    let commit_sha = match params.commit_sha.clone() {
        Some(sha) => sha,
        None => match git_output(&["rev-parse", "HEAD"]).await {
            Some(sha) => sha,
            None if proposed => std::env::var("GITHUB_SHA").unwrap_or_default(),
            None => anyhow::bail!(
                "--commit-sha is required (not in a git repository, or git not found)"
            ),
        },
    };

    let commit_branch = match params
        .commit_branch
        .clone()
        .or_else(|| pr.as_ref()?.branch.map(str::to_owned))
    {
        Some(branch) => Some(branch),
        None => git_output(&["branch", "--show-current"]).await,
    };

    let mut repo_url = params.repo_url.clone();
    if proposed && repo_url.is_none() {
        repo_url = params
            .context_pr
            .as_deref()
            .and_then(|url| url.rsplit_once("/pull/"))
            .map(|(repo, _)| repo.to_owned())
            .or_else(|| pr.as_ref()?.repo_url.map(str::to_owned));
        if repo_url.is_none() {
            repo_url = git_output(&["remote", "get-url", "origin"]).await;
        }
    }
    let reference = crate::models::reference::Reference {
        commit_sha,
        commit_branch,
        commit_message: params.commit_message.clone(),
        version: params.version.clone(),
        repo_url,
    };

    let slug = grpc
        .annotate_artifact(
            &artifact_id,
            &metadata,
            &source,
            &context,
            &project,
            &reference,
            params.annotation_only,
        )
        .await
        .context("annotate artifact")?;

    Ok(AnnotatedRelease {
        slug,
        artifact_id: artifact_id.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proposal_detects_the_base_repo_and_branch_and_accepts_explicit_pr_numbers() {
        let event = serde_json::json!({
            "number": 12,
            "pull_request": {
                "html_url": "https://github.com/acme/infra/pull/12",
                "head": { "ref": "feature" },
                "base": { "ref": "main", "repo": { "html_url": "https://github.com/acme/infra" } }
            }
        });
        let detected = GitHubPullRequest::from_event(&event).unwrap();
        assert_eq!(detected.number.get(), 12);
        assert_eq!(detected.branch, Some("main"));
        assert_eq!(detected.repo_url, Some("https://github.com/acme/infra"));
        assert_eq!(pr_number(detected.url.unwrap()), Some(detected.number));
        assert_eq!(pr_number("45").unwrap().get(), 45);
        assert!(pr_number("0").is_none());
        assert!(pr_number("https://github.com/acme/infra/issues/45").is_none());
        assert!(GitHubPullRequest::from_event(&serde_json::json!({"number": 22})).is_none());
        let partial = serde_json::json!({"pull_request": {"number": 12}});
        assert_eq!(
            GitHubPullRequest::from_event(&partial)
                .unwrap()
                .number
                .get(),
            12
        );
    }

    #[tokio::test]
    async fn staged_zip_upload_requires_an_exact_matching_pin_and_round_trips_bytes() {
        use sha2::{Digest, Sha256};

        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("collector.zip");
        let body = b"\xff\0PK\x03\x04\r\n";
        std::fs::write(&file, body).unwrap();
        let path = "shared/^shared$/forest/terraform@1/data/collector.zip";
        let pin = format!("{path}={}", hex::encode(Sha256::digest(body)));
        let pins = [pin.clone()];
        let pins = zip_pins(&pins).unwrap();
        let content = deployment_content(&file, path, Some(pins[path]))
            .await
            .unwrap();
        assert_eq!(
            native_asset::bytes("data/collector.zip", &content)
                .unwrap()
                .as_ref(),
            body
        );
        assert!(deployment_content(&file, path, None).await.is_err());
        assert!(zip_pins(&[pin.clone(), pin.clone()]).is_err());
        for invalid in ["*", "../collector", "secure/collector"] {
            assert!(zip_pins(&[pin.replace("data/collector", invalid)]).is_err());
        }
        std::fs::write(&file, b"changed").unwrap();
        assert!(
            deployment_content(&file, path, Some(pins[path]))
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn ordinary_terraform_annotation_encodes_binary_assets_without_file_pins() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("icon.png");
        let bytes = [0x89, b'P', b'N', b'G', 0x00, 0xff];
        tokio::fs::write(&file, bytes).await.unwrap();
        let path = "prod/^example$/forest/terraform@1/assets/icon.png";
        let content = deployment_content(&file, path, None).await.unwrap();
        assert_eq!(
            native_asset::source_bytes("assets/icon.png", &content)
                .unwrap()
                .as_ref(),
            bytes
        );
    }

    #[tokio::test]
    async fn ordinary_component_zip_paths_still_carry_plain_text() {
        let dir = tempfile::tempdir().unwrap();
        let path = "prod/^platform-prod$/forest/terraform@1/layers/collector.zip";
        let file = dir.path().join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, "component text\n").unwrap();
        assert_eq!(
            deployment_content(&file, path, None).await.unwrap(),
            "component text\n"
        );
    }

    #[cfg(unix)]
    #[test]
    fn zip_staging_refuses_a_linked_deployment_or_parent_directory() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real");
        let files = real.join("deployment");
        std::fs::create_dir_all(&files).unwrap();
        std::fs::write(files.join("collector.zip"), b"PK").unwrap();
        let link = dir.path().join(".forest");
        std::os::unix::fs::symlink(real, &link).unwrap();
        assert!(deployment_files_in(&link).is_err());
        assert!(deployment_files_in(&link.join("deployment")).is_err());
    }

    #[test]
    fn format_name_yields_the_slug_alone() {
        let row = AnnotatedRelease {
            slug: "humbly-handsome-emu".into(),
            artifact_id: "0de05556-c9f4-4532-bc6b-5a3e29ba6a16".into(),
        };

        let out = crate::cli::output::render(&crate::cli::output::OutputFormat::Name, &[row]);

        assert_eq!(out, "humbly-handsome-emu\n");
    }

    #[test]
    fn format_json_carries_slug_and_artifact_id() {
        let row = AnnotatedRelease {
            slug: "humbly-handsome-emu".into(),
            artifact_id: "0de05556-c9f4-4532-bc6b-5a3e29ba6a16".into(),
        };

        let out = crate::cli::output::render(&crate::cli::output::OutputFormat::Json, &[row]);
        let parsed: serde_json::Value = serde_json::from_str(&out).expect("valid json");

        assert_eq!(parsed[0]["slug"], "humbly-handsome-emu");
        assert_eq!(
            parsed[0]["artifact_id"],
            "0de05556-c9f4-4532-bc6b-5a3e29ba6a16"
        );
    }

    #[test]
    fn a_missing_deployment_dir_is_empty_not_an_error() {
        let missing = Path::new(".forest/deployment-does-not-exist-data-637");
        assert!(!missing.exists());

        assert_eq!(deployment_files_in(missing).unwrap(), Vec::<PathBuf>::new());
    }

    #[test]
    fn an_existing_dir_yields_its_files_and_no_directories() {
        let files = deployment_files_in(Path::new("src/cli/release")).unwrap();

        assert!(
            files.iter().any(|f| f.ends_with("annotate.rs")),
            "expected to find this very file, got {files:?}"
        );
        assert!(
            files.iter().all(|f| f.is_file()),
            "directories leaked into the walk: {files:?}"
        );
    }
}
