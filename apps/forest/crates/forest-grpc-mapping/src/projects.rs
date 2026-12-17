use anyhow::Context;
use forest_domain::projects::{ProjectMetadata, ProjectRecord, ProjectVisibility};
use forest_grpc_interface::{Project, ProjectMetadata as ProtoMetadata};
use forest_persistence::repositories::projects::ProjectsError;
use tonic::Status;

use crate::error::legacy_internal_status;

/// Every project-scoped RPC carries the project it means. A missing one is a
/// client fault rather than a not-found, which is the status the handlers
/// answered with before they moved.
#[allow(clippy::result_large_err)]
pub fn required_project(project: Option<Project>) -> Result<Project, Status> {
    project
        .context("project is required")
        .map_err(legacy_internal_status)
}

/// The one error conversion. A project that does not exist answers `not_found`
/// with the store's own sentence, which matched `release_registry::get_project_id`
/// before it moved; everything else answers `internal`.
pub fn project_status(error: ProjectsError) -> Status {
    let error = anyhow::Error::new(error).context("resolve project");
    if let Some(ProjectsError::NotFound(message)) = error.downcast_ref::<ProjectsError>() {
        tracing::debug!(target: "forest_server::grpc::artifacts", "grpc not found: {error:#}");
        Status::not_found(message.as_str())
    } else {
        legacy_internal_status(error)
    }
}

pub fn visibility(value: &str) -> Result<ProjectVisibility, Status> {
    ProjectVisibility::parse(value).ok_or_else(|| {
        Status::invalid_argument(format!(
            "visibility must be \"public\" or \"private\", got {value:?}"
        ))
    })
}

pub fn from_metadata(metadata: ProtoMetadata) -> ProjectMetadata {
    ProjectMetadata {
        git_url: metadata.git_url,
        homepage: metadata.homepage,
        docs_url: metadata.docs_url,
        support_url: metadata.support_url,
        domain: metadata.domain,
        owner: metadata.owner,
        tags: metadata.tags,
    }
}

pub fn to_proto(record: ProjectRecord) -> Project {
    let ProjectMetadata {
        git_url,
        homepage,
        docs_url,
        support_url,
        domain,
        owner,
        tags,
    } = record.metadata;
    Project {
        organisation: record.organisation,
        project: record.project,
        readme: record.readme,
        description: record.description,
        metadata: Some(ProtoMetadata {
            git_url,
            homepage,
            docs_url,
            support_url,
            domain,
            owner,
            tags,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tonic::Code;

    #[test]
    fn a_missing_project_is_not_found_but_a_lookup_failure_is_internal() {
        let missing = project_status(ProjectsError::NotFound(
            "project not found: acme/web".into(),
        ));
        assert_eq!(missing.code(), Code::NotFound);
        assert_eq!(missing.message(), "project not found: acme/web");

        let failed = project_status(ProjectsError::Internal(anyhow::anyhow!(
            "database unavailable"
        )));
        assert_eq!(failed.code(), Code::Internal);
        assert_eq!(failed.message(), "resolve project");
    }
}
