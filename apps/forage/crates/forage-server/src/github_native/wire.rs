use std::collections::{BTreeMap, HashMap};

use forage_core::integrations::github_pr::{CommitSha, PrTarget};
use forage_grpc::{AnnotateReleaseRequest, ArtifactContext, Ref, Source, UploadArtifactRequest};
use sha2::{Digest, Sha256};

use crate::providers::github_annotations::GitHubAnnotationError;
use crate::providers::github_annotations::pr_inputs::native::{
    Account, CommitDetails, NativeRevision, PrDetails,
};

use super::route::{DESTINATION, PREVIEW, PUSH, Route};

const PR_MARKER: &str = "forest_pr_preview";
const PR_HEAD: &str = "forest_pr_head";
const PR_BASE: &str = "forest_pr_base";
const PR_CANDIDATE: &str = "forest_pr_candidate";
const PR_BRANCH: &str = "forest_pr_target_branch";
const PR_INSTALLATION: &str = "forest_pr_installation_id";
const PR_REPOSITORY: &str = "forest_pr_repository_id";
const PR_NUMBER: &str = "forest_pr_number";

type Package = (Vec<UploadArtifactRequest>, BTreeMap<String, String>);

pub(super) fn encode_package(
    route: &Route<'_>,
    files: Vec<(String, Vec<u8>)>,
) -> anyhow::Result<Package> {
    use forest_manifest::native_asset;
    let selector = format!("^{}$", route.destination);
    let root = format!("{}/{selector}/forest/terraform@1", route.environment);
    let config = serde_json::to_vec(&serde_json::json!({
        "env": route.environment,
        "destination": selector,
        "destination_type": "forest/terraform@1",
        "config": null,
    }))?;
    let mut pins = BTreeMap::new();
    let wire = files
        .into_iter()
        .chain([("forest/config.json".into(), config)])
        .map(|(name, bytes)| {
            let digest = format!("{:x}", Sha256::digest(&bytes));
            let file_name = format!("{root}/{name}");
            if name.ends_with(".zip") && native_asset::deployment_zip(&file_name).is_none() {
                return Err(GitHubAnnotationError::InvalidResponse);
            }
            let file_content = native_asset::encode_source(&name, bytes)
                .map_err(|_| GitHubAnnotationError::InvalidResponse)?;
            pins.insert(name, digest);
            // UploadArtifact stores the coordinates separately; it never derives
            // them from the filename prefix.
            Ok(UploadArtifactRequest {
                env: route.environment.into(),
                destination: selector.clone(),
                file_name,
                file_content,
                category: "deployment".into(),
                ..Default::default()
            })
        })
        .collect::<Result<_, GitHubAnnotationError>>()?;
    Ok((wire, pins))
}

/// Display metadata from GitHub's API and the signed webhook. Never authority.
#[derive(Default)]
pub(super) struct Details {
    /// The pushed commit. For a preview, the pull request head: the candidate
    /// is GitHub's synthetic test merge.
    pub commit: CommitDetails,
    pub pull_request: Option<PrDetails>,
    pub actor: Option<String>,
    pub before: Option<String>,
}

pub(super) fn annotation(
    route: &Route<'_>,
    artifact_id: String,
    pins: BTreeMap<String, String>,
    sha: CommitSha,
    preview: Option<&(PrTarget, NativeRevision)>,
    details: &Details,
) -> AnnotateReleaseRequest {
    let repo_url = route.repository_url();
    let commit_message = message(&details.commit.message);
    let pull_request = details.pull_request.as_ref();
    let pr_title = pull_request.and_then(|pr| line(pr.title.as_deref()?, TITLE_CHARS));
    let mut metadata = display_metadata(&repo_url, sha, preview.is_some(), details);
    metadata.extend([
        (DESTINATION.into(), route.destination.into()),
        (
            forest_manifest::native_asset::SOURCE_CODEC_KEY.into(),
            forest_manifest::native_asset::SOURCE_CODEC_V1.into(),
        ),
        (
            "forest_github_source_sha256".into(),
            route.source_sha256.clone(),
        ),
        (
            "forest_native_files".into(),
            serde_json::to_string(&pins).expect("string map"),
        ),
        (
            "forest_native_repository_id".into(),
            route.repository.repository_id().to_string(),
        ),
        (
            "forest_native_installation_id".into(),
            route.repository.installation_id().to_string(),
        ),
    ]);
    let (source, context, version) = if let Some((target, revision)) = preview {
        metadata.extend(pr_metadata(route, target, *revision));
        let url = format!("{repo_url}/pull/{}", target.number());
        (
            PREVIEW,
            ArtifactContext {
                title: match pr_title {
                    Some(title) => format!("{title} (#{})", target.number()),
                    None => format!("PR #{}", target.number()),
                },
                web: Some(url.clone()),
                pr: Some(url),
                description: None,
            },
            None,
        )
    } else {
        (
            PUSH,
            ArtifactContext {
                title: commit_message
                    .as_deref()
                    .and_then(|message| line(message.lines().next()?, TITLE_CHARS))
                    .unwrap_or_else(|| format!("Push to {}", route.branch())),
                web: Some(format!("{repo_url}/commit/{}", sha.as_str())),
                pr: pull_request.map(|pr| format!("{repo_url}/pull/{}", pr.number)),
                description: None,
            },
            Some(format!("{}-{}", route.branch(), &sha.as_str()[..7])),
        )
    };
    AnnotateReleaseRequest {
        artifact_id,
        metadata,
        source: Some(Source {
            source_type: Some(source.into()),
            ..Default::default()
        }),
        context: Some(context),
        project: Some(route.project()),
        r#ref: Some(Ref {
            commit_sha: sha.as_str().into(),
            branch: Some(route.branch().into()),
            repo_url: Some(repo_url),
            commit_message,
            version,
        }),
        annotation_only: false,
    }
}

const TITLE_CHARS: usize = 200;
const FIELD_CHARS: usize = 256;
const MESSAGE_BYTES: usize = 8 * 1024;

fn line(value: &str, limit: usize) -> Option<String> {
    let clean: String = value.chars().filter(|c| !c.is_control()).collect();
    let clean: String = clean.trim().chars().take(limit).collect();
    let clean = clean.trim_end();
    (!clean.is_empty()).then(|| clean.into())
}

fn message(value: &str) -> Option<String> {
    let clean: String = value
        .chars()
        .filter(|c| *c == '\n' || !c.is_control())
        .collect();
    let clean = clean.trim();
    let mut end = clean.len().min(MESSAGE_BYTES);
    while !clean.is_char_boundary(end) {
        end -= 1;
    }
    let clean = clean[..end].trim_end();
    (!clean.is_empty()).then(|| clean.into())
}

fn field(value: Option<&String>) -> Option<String> {
    line(value?, FIELD_CHARS)
}

fn login(account: Option<&Account>) -> Option<String> {
    line(&account?.login, FIELD_CHARS)
}

/// Every key is dotted, so none can collide with a `forest_*` authority key.
fn display_metadata(
    repo_url: &str,
    sha: CommitSha,
    preview: bool,
    details: &Details,
) -> HashMap<String, String> {
    let commit = &details.commit;
    let pull_request = details.pull_request.as_ref();
    let pr_url = pull_request.map(|pr| format!("{repo_url}/pull/{}", pr.number));
    let pr_author = pull_request.and_then(|pr| pr.author.as_ref());
    let (account, signature) = if preview {
        let same = pr_author.is_some_and(|author| {
            commit
                .author
                .account
                .as_ref()
                .is_some_and(|linked| linked.login == author.login)
        });
        (pr_author, same.then_some(&commit.author))
    } else {
        (commit.author.account.as_ref(), Some(&commit.author))
    };
    let compare_url = if preview {
        pr_url.as_ref().map(|url| format!("{url}/files"))
    } else {
        details
            .before
            .as_deref()
            .and_then(|before| CommitSha::parse(before).ok())
            .or(commit.first_parent)
            .map(|base| format!("{repo_url}/compare/{}...{}", base.as_str(), sha.as_str()))
    };
    let mut metadata: HashMap<String, String> = [
        ("forest.author.github_login", login(account)),
        (
            "forest.author.github_user_id",
            account.map(|account| account.id.to_string()),
        ),
        (
            "forest.author.name",
            field(signature.and_then(|s| s.name.as_ref())),
        ),
    ]
    .into_iter()
    .filter_map(|(key, value)| Some((key.to_owned(), value?)))
    .collect();
    if !metadata.is_empty() {
        metadata.insert("forest.author.origin".into(), "github-api".into());
    }
    metadata.extend(
        [
            (
                "forest.commit.author_name",
                field(commit.author.name.as_ref()),
            ),
            (
                "forest.commit.author_email",
                field(commit.author.email.as_ref()),
            ),
            (
                "forest.commit.author_login",
                login(commit.author.account.as_ref()),
            ),
            (
                "forest.commit.committer_name",
                field(commit.committer.name.as_ref()),
            ),
            (
                "forest.commit.committer_email",
                field(commit.committer.email.as_ref()),
            ),
            (
                "forest.commit.committer_login",
                login(commit.committer.account.as_ref()),
            ),
            ("forest.commit.compare_url", compare_url),
            (
                "forest.pr.number",
                pull_request.map(|pr| pr.number.to_string()),
            ),
            (
                "forest.pr.title",
                pull_request.and_then(|pr| line(pr.title.as_deref()?, TITLE_CHARS)),
            ),
            ("forest.pr.author", login(pr_author)),
            ("forest.pr.url", pr_url),
            (
                "forest.pr.branch",
                field(pull_request.and_then(|pr| pr.branch.as_ref())),
            ),
            ("forest.actor.login", field(details.actor.as_ref())),
        ]
        .into_iter()
        .filter_map(|(key, value)| Some((key.to_owned(), value?))),
    );
    metadata
}

fn pr_metadata(route: &Route<'_>, target: &PrTarget, r: NativeRevision) -> [(String, String); 8] {
    [
        (PR_MARKER, "native".into()),
        (PR_BRANCH, route.branch().into()),
        (PR_BASE, r.base.as_str().into()),
        (PR_HEAD, r.head.as_str().into()),
        (PR_CANDIDATE, r.candidate.as_str().into()),
        (PR_NUMBER, target.number().to_string()),
        (
            PR_INSTALLATION,
            route.repository.installation_id().to_string(),
        ),
        (PR_REPOSITORY, route.repository.repository_id().to_string()),
    ]
    .map(|(k, v)| (k.into(), v))
}
