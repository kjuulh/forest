use std::collections::{BTreeMap, HashMap};

use forage_core::integrations::github_pr::{CommitSha, PrTarget};
use forage_grpc::{AnnotateReleaseRequest, ArtifactContext, Ref, Source, UploadArtifactRequest};
use sha2::{Digest, Sha256};

use crate::providers::github_annotations::GitHubAnnotationError;
use crate::providers::github_annotations::pr_inputs::native::NativeRevision;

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
            let file_content = if name.ends_with(".zip") {
                if native_asset::deployment_zip(&file_name).is_none() {
                    return Err(GitHubAnnotationError::InvalidResponse);
                }
                native_asset::encode_zip(&name, &bytes)
                    .map_err(|_| GitHubAnnotationError::InvalidResponse)?
            } else {
                let text =
                    String::from_utf8(bytes).map_err(|_| GitHubAnnotationError::InvalidResponse)?;
                native_asset::bytes(&name, &text)
                    .map_err(|_| GitHubAnnotationError::InvalidResponse)?;
                text
            };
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

pub(super) fn annotation(
    route: &Route<'_>,
    artifact_id: String,
    pins: BTreeMap<String, String>,
    sha: CommitSha,
    preview: Option<&(PrTarget, NativeRevision)>,
) -> AnnotateReleaseRequest {
    let repo_url = route.repository_url();
    let mut metadata: HashMap<String, String> = HashMap::from([
        (DESTINATION.into(), route.destination.into()),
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
    let (source, context) = if let Some((target, revision)) = preview {
        metadata.extend(pr_metadata(route, target, *revision));
        let url = format!("{repo_url}/pull/{}", target.number());
        (
            PREVIEW,
            ArtifactContext {
                title: format!("PR #{}", target.number()),
                web: Some(url.clone()),
                pr: Some(url),
                description: None,
            },
        )
    } else {
        (
            PUSH,
            ArtifactContext {
                title: format!("Push to {}", route.branch()),
                web: Some(format!("{repo_url}/commit/{}", sha.as_str())),
                ..Default::default()
            },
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
            ..Default::default()
        }),
        annotation_only: false,
    }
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
