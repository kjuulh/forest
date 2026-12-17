use anyhow::Context;
use forest_domain::artifacts::StagingArtifactID;
use forest_grpc_interface::{
    ArtifactFile, BeginUploadArtifactResponse, CommitArtifactRequest, CommitArtifactResponse,
    GetArtifactFilesRequest, GetArtifactFilesResponse, GetArtifactSpecResponse,
    UploadArtifactRequest,
};
use forest_persistence::repositories::artifacts::{ArtifactFileEntry, NewArtifactFile};
use tonic::Status;
use uuid::Uuid;

use crate::error::GrpcErrorExt;

#[allow(clippy::result_large_err)]
pub fn artifact_id(value: &str) -> Result<Uuid, Status> {
    value.parse().context("artifact_id").to_internal_error()
}

#[allow(clippy::result_large_err)]
pub fn commit_upload_id(request: &CommitArtifactRequest) -> Result<StagingArtifactID, Status> {
    request
        .upload_id
        .as_str()
        .try_into()
        .context("upload id")
        .to_internal_error()
}

#[allow(clippy::result_large_err)]
pub fn upload_file(
    request: &UploadArtifactRequest,
) -> Result<(StagingArtifactID, NewArtifactFile<'_>), Status> {
    let id = request
        .upload_id
        .as_str()
        .try_into()
        .context("artifact id")
        .to_internal_error()?;
    let category = if request.category.is_empty() {
        "deployment"
    } else {
        &request.category
    };
    Ok((
        id,
        NewArtifactFile {
            name: &request.file_name,
            content: &request.file_content,
            env: &request.env,
            destination: &request.destination,
            category,
        },
    ))
}

pub fn requested_category(request: &GetArtifactFilesRequest) -> Option<&str> {
    request.category.as_deref().filter(|c| !c.is_empty())
}

pub fn begin_upload_response(id: StagingArtifactID) -> BeginUploadArtifactResponse {
    BeginUploadArtifactResponse {
        upload_id: id.to_string(),
    }
}

pub fn commit_response(id: Uuid) -> CommitArtifactResponse {
    CommitArtifactResponse {
        artifact_id: id.to_string(),
    }
}

pub fn spec_response(content: String) -> GetArtifactSpecResponse {
    GetArtifactSpecResponse { content }
}

pub fn files_response(files: Vec<ArtifactFileEntry>) -> GetArtifactFilesResponse {
    GetArtifactFilesResponse {
        files: files
            .into_iter()
            .map(|f| ArtifactFile {
                file_name: f.file_name,
                category: f.category,
                env: f.env,
                destination: f.destination,
                content: f.content,
            })
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tonic::Code;

    #[test]
    fn invalid_ids_keep_the_status_message_of_the_operation_that_parses_them() {
        let invalid = "invalid-upload-id".to_owned();
        let upload = UploadArtifactRequest {
            upload_id: invalid.clone(),
            ..Default::default()
        };
        let commit = CommitArtifactRequest { upload_id: invalid };
        for (error, message) in [
            (upload_file(&upload).err().unwrap(), "artifact id"),
            (commit_upload_id(&commit).err().unwrap(), "upload id"),
            (artifact_id("invalid-uuid").unwrap_err(), "artifact_id"),
        ] {
            assert_eq!(error.code(), Code::Internal);
            assert_eq!(error.message(), message);
        }
    }
}
