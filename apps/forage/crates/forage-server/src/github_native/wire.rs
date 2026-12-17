use std::collections::HashMap;

use forage_core::integrations::github_pr::CommitSha;
use forage_grpc::{
    AnnotateReleaseRequest, Artifact, ArtifactContext, Ref, Source, UploadArtifactRequest,
};

use crate::providers::github_annotations::GitHubAnnotationError;
use crate::providers::github_annotations::pr_inputs::native::{Account, CommitDetails, PrDetails};

use super::route::{PR_NUMBER, PREVIEW, PUSH, Route};

const PR_EVENT: &str = "forest_pr_event_fingerprint";
const OBSERVED_PR_NUMBER: &str = "forest.pr.number";

/// The webhook producer records the observed PR separately from the proposal
/// number. A prepared proposal must not be resumed as a native upload.
pub(super) fn native_proposal(annotation: &Artifact) -> bool {
    annotation
        .metadata
        .get(OBSERVED_PR_NUMBER)
        .is_some_and(|number| annotation.metadata.get(PR_NUMBER) == Some(number))
}

/// The ordinary project annotation lookup already scopes the result to the project.
pub(super) fn previous_annotation<'a>(
    annotations: &'a [Artifact],
    route: &Route<'_>,
    sha: CommitSha,
    pull_number: Option<u64>,
    refresh_event: Option<&str>,
) -> Option<&'a Artifact> {
    let source = if pull_number.is_some() { PREVIEW } else { PUSH };
    annotations.iter().find(|annotation| {
        annotation
            .source
            .as_ref()
            .and_then(|s| s.source_type.as_deref())
            == Some(source)
            && matching_ref(route, annotation)
                .is_some_and(|r| refresh_event.is_some() || r.commit_sha == sha.as_str())
            && match pull_number {
                Some(number) => {
                    native_proposal(annotation)
                        && annotation_pr_number(annotation) == Some(number)
                        && annotation.metadata.get(PR_EVENT).map(String::as_str) == refresh_event
                }
                None => true,
            }
    })
}

pub(super) fn annotation_pr_number(annotation: &Artifact) -> Option<u64> {
    annotation
        .metadata
        .get(PR_NUMBER)?
        .parse::<std::num::NonZeroU64>()
        .ok()
        .map(|n| n.get())
}

pub(super) fn matching_ref<'a>(route: &Route<'_>, annotation: &'a Artifact) -> Option<&'a Ref> {
    let repo_url = route.repository_url();
    let reference = annotation.r#ref.as_ref()?;
    (reference.branch.as_deref() == Some(route.branch())
        && reference
            .repo_url
            .as_ref()
            .is_some_and(|url| url.eq_ignore_ascii_case(&repo_url))
        && annotation.project.as_ref().is_some_and(|project| {
            project.organisation == route.organisation && project.project == route.project_name()
        }))
    .then_some(reference)
}

pub(super) fn encode_source(
    files: Vec<(String, Vec<u8>)>,
) -> Result<Vec<(String, String)>, GitHubAnnotationError> {
    files
        .into_iter()
        .map(|(name, bytes)| {
            let wire = forest_manifest::native_asset::encode_source(&name, bytes)
                .map_err(|_| GitHubAnnotationError::InvalidResponse)?;
            Ok((name, wire))
        })
        .collect()
}

pub(super) fn package_for(
    route: &Route<'_>,
    files: impl IntoIterator<Item = (String, String)>,
) -> Vec<UploadArtifactRequest> {
    let selector = format!("^{}$", route.destination);
    let root = format!("{}/{selector}/forest/terraform@1", route.environment);
    let config = serde_json::json!({
        "env": route.environment,
        "destination": selector,
        "destination_type": "forest/terraform@1",
        "config": null,
    })
    .to_string();
    files
        .into_iter()
        .chain([("forest/config.json".into(), config)])
        .map(|(name, file_content)| UploadArtifactRequest {
            env: route.environment.into(),
            destination: selector.clone(),
            file_name: format!("{root}/{name}"),
            file_content,
            category: "deployment".into(),
            ..Default::default()
        })
        .collect()
}

/// Metadata from GitHub's API and the signed webhook. For a push, a verified
/// pull request association also makes the release eligible for merge approval.
#[derive(Default)]
pub(super) struct Details {
    /// The pushed commit. For a preview, the pull request head: the candidate
    /// is GitHub's synthetic test merge.
    pub commit: CommitDetails,
    pub pull_request: Option<PrDetails>,
    pub actor: Option<String>,
    pub before: Option<String>,
    /// Only lifecycle events can request a new plan for the same revision.
    pub refresh_event: Option<String>,
}

pub(super) fn annotation(
    route: &Route<'_>,
    artifact_id: String,
    sha: CommitSha,
    pull_number: Option<u64>,
    details: &Details,
) -> AnnotateReleaseRequest {
    let repo_url = route.repository_url();
    let commit_message = message(&details.commit.message);
    let pull_request = details.pull_request.as_ref();
    let pr_title = pull_request.and_then(|pr| line(pr.title.as_deref()?, TITLE_CHARS));
    let mut metadata = display_metadata(&repo_url, sha, pull_number.is_some(), details);
    metadata.insert(
        forest_manifest::native_asset::SOURCE_CODEC_KEY.into(),
        forest_manifest::native_asset::SOURCE_CODEC_V1.into(),
    );
    let (source, context, version) = if let Some(number) = pull_number {
        metadata.insert(PR_NUMBER.into(), number.to_string());
        metadata.insert(OBSERVED_PR_NUMBER.into(), number.to_string());
        if let Some(event) = &details.refresh_event {
            metadata.insert(PR_EVENT.into(), event.clone());
        }
        let url = format!("{repo_url}/pull/{number}");
        (
            PREVIEW,
            ArtifactContext {
                title: match pr_title {
                    Some(title) => format!("{title} (#{number})"),
                    None => format!("PR #{number}"),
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
    let before = (!preview)
        .then(|| details.before.as_deref())
        .flatten()
        .and_then(|before| CommitSha::parse(before).ok())
        .filter(|before| before.as_str().bytes().any(|b| b != b'0'));
    let compare_url = if preview {
        pr_url.as_ref().map(|url| format!("{url}/files"))
    } else {
        before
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
                "forest.commit.before",
                before.map(|before| before.as_str().to_owned()),
            ),
            (
                OBSERVED_PR_NUMBER,
                pull_request
                    .filter(|_| !preview)
                    .map(|pr| pr.number.to_string()),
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
