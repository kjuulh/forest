use forest_domain::projects::{ProjectMetadata, ProjectRecord, ProjectVisibility};
use forest_grpc_interface::{Project, ProjectMetadata as ProtoMetadata};
use tonic::Status;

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
