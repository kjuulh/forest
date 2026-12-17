use anyhow::Context;
use forest_grpc_interface as pb;
use forest_persistence::repositories::registry::{
    BinaryArtifact, ComponentVersion, ComponentVersionInfo, DetailMetadata, DownloadBinaryError,
    OrgToolRow, SummaryRow, ToolFacetRow, external_tool_upstream_host, tool_facet,
};
use serde_json::Value;
use tonic::Status;
use uuid::Uuid;

pub use crate::error::internal_message_status as internal_status;

pub fn upload_context(value: &str) -> Result<Uuid, Status> {
    value
        .parse()
        .map_err(|_| Status::invalid_argument("invalid upload_context UUID"))
}

pub fn upload_context_detailed(value: &str) -> Result<Uuid, Status> {
    value
        .parse()
        .context("invalid upload_context UUID")
        .map_err(|e| Status::invalid_argument(e.to_string()))
}

pub fn staged_organisation(
    result: Result<Option<String>, impl std::fmt::Display>,
) -> Result<String, Status> {
    result
        .map_err(|e| Status::internal(format!("failed to resolve upload: {e}")))?
        .ok_or_else(|| Status::not_found("upload not found or already committed"))
}

pub fn unpublish_reason(req: &pb::UnpublishVersionRequest) -> Option<&str> {
    (!req.reason.is_empty()).then_some(req.reason.as_str())
}

pub fn upload_started(id: Uuid) -> pb::BeginUploadResponse {
    pb::BeginUploadResponse {
        upload_context: id.to_string(),
    }
}

pub fn version_unpublished(unpublished: bool) -> pb::UnpublishVersionResponse {
    pb::UnpublishVersionResponse { unpublished }
}

pub fn binary_uploaded(size_bytes: u64) -> pb::UploadBinaryResponse {
    pb::UploadBinaryResponse { size_bytes }
}

pub fn binary_metadata(
    first: Option<Result<pb::UploadBinaryRequest, Status>>,
) -> Result<pb::UploadBinaryMetadata, Status> {
    let first = first
        .ok_or_else(|| Status::invalid_argument("empty stream"))?
        .map_err(internal_status)?;
    match first.msg {
        Some(pb::upload_binary_request::Msg::Metadata(metadata)) => Ok(metadata),
        _ => Err(Status::invalid_argument("first message must be metadata")),
    }
}

pub fn binary_chunk(message: Result<pb::UploadBinaryRequest, Status>) -> Result<Vec<u8>, Status> {
    match message.map_err(internal_status)?.msg {
        Some(pb::upload_binary_request::Msg::Chunk(chunk)) => Ok(chunk),
        _ => Err(Status::invalid_argument("expected chunk after metadata")),
    }
}

pub fn component(value: ComponentVersion) -> pb::Component {
    pb::Component {
        id: value.id,
        version: value.version,
    }
}

pub fn version(value: ComponentVersionInfo) -> pb::ComponentVersionInfo {
    pb::ComponentVersionInfo {
        version: value.version,
        protocol_version: value.protocol_version,
        kind: value.kind,
        platforms: value.platforms,
        created_at: value.created_at,
    }
}

pub fn org_tool(row: OrgToolRow) -> pb::OrgToolEntry {
    pb::OrgToolEntry {
        organisation: row.organisation,
        name: row.name,
        latest_version: row.latest_version,
        shape: shape(&row.shape),
        upstream_host: row.upstream_host.unwrap_or_default(),
        tool: row.tool.map(wire_tool),
    }
}

fn wire_tool(tool: ToolFacetRow) -> pb::ToolFacet {
    pb::ToolFacet {
        name: tool.name,
        argv_passthrough: tool.argv_passthrough,
        description: tool.description.unwrap_or_default(),
    }
}

fn shape(value: &str) -> i32 {
    (match value {
        "component" => pb::ComponentShape::Component,
        "hybrid_component" => pb::ComponentShape::Hybrid,
        "tool_binary" => pb::ComponentShape::ToolBinary,
        "tool_external" => pb::ComponentShape::ToolExternal,
        _ => pb::ComponentShape::Unspecified,
    }) as i32
}

pub fn summary(row: SummaryRow) -> pb::ComponentSummary {
    summary_with_manifest(
        pb::ComponentSummary {
            organisation: row.organisation,
            name: row.name,
            latest_version: row.version,
            kind: row.kind,
            created_at: row.created.to_rfc3339(),
            updated_at: row.updated.to_rfc3339(),
            version_count: row.version_count as i32,
            visibility: row.visibility,
            ..Default::default()
        },
        &row.shape,
        &row.manifest_json,
    )
}

fn summary_with_manifest(
    mut summary: pb::ComponentSummary,
    shape_name: &str,
    manifest: &str,
) -> pb::ComponentSummary {
    let manifest: Option<Value> = serde_json::from_str(manifest).ok();
    let field = |key| manifest.as_ref().and_then(|value| value.get(key));
    summary.shape = shape(shape_name);
    summary.description = field("description")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .into();
    summary.tool = manifest.as_ref().and_then(tool_facet).map(wire_tool);
    summary.methods = field("methods")
        .and_then(Value::as_array)
        .map(|methods| {
            methods
                .iter()
                .filter_map(|method| method.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    if shape_name == "tool_external" {
        summary.upstream_host = manifest
            .as_ref()
            .and_then(external_tool_upstream_host)
            .unwrap_or_default();
    }
    summary
}

pub fn detail(
    organisation: &str,
    name: &str,
    latest_version: String,
    metadata: DetailMetadata,
    versions: Vec<ComponentVersionInfo>,
    manifest_json: String,
    readme: String,
) -> pb::GetComponentDetailResponse {
    let summary = summary_with_manifest(
        pb::ComponentSummary {
            organisation: organisation.into(),
            name: name.into(),
            latest_version,
            kind: metadata.kind,
            version_count: versions.len() as i32,
            visibility: metadata.visibility,
            ..Default::default()
        },
        &metadata.shape,
        &manifest_json,
    );
    pb::GetComponentDetailResponse {
        summary: Some(summary),
        versions: versions.into_iter().map(version).collect(),
        readme,
        manifest_json,
        owners: vec![],
    }
}

pub fn public_detail(
    detail: pb::GetComponentDetailResponse,
) -> pb::GetPublicComponentDetailResponse {
    pb::GetPublicComponentDetailResponse {
        summary: detail.summary,
        versions: detail.versions,
        readme: detail.readme,
        manifest_json: detail.manifest_json,
        owners: detail.owners,
    }
}

pub fn component_not_found(organisation: &str, name: &str) -> Status {
    Status::not_found(format!("component not found: {organisation}/{name}"))
}

pub fn manifest_not_found(organisation: &str, name: &str, version: &str) -> Status {
    Status::not_found(format!(
        "manifest not found for {organisation}/{name}@{version}"
    ))
}

pub fn file_resolution_status(error: anyhow::Error) -> Status {
    Status::internal(format!("failed to resolve component: {error}"))
}

pub fn download_binary_status(error: DownloadBinaryError) -> Status {
    match error {
        DownloadBinaryError::NotFound(_) => Status::not_found(error.to_string()),
        DownloadBinaryError::DigestChanged { .. } => Status::failed_precondition(error.to_string()),
        DownloadBinaryError::OutOfRange { .. } => Status::out_of_range(error.to_string()),
        DownloadBinaryError::Other(error) => stream_status(error),
    }
}

pub fn stream_status(error: anyhow::Error) -> Status {
    Status::internal(format!("{error:#}"))
}

pub fn component_file(file_path: String, file_content: Vec<u8>) -> pb::GetComponentFilesResponse {
    pb::GetComponentFilesResponse {
        msg: Some(pb::get_component_files_response::Msg::ComponentFile(
            pb::ComponentFile {
                file_path,
                file_content,
            },
        )),
    }
}

pub fn component_files_done() -> pb::GetComponentFilesResponse {
    pb::GetComponentFilesResponse {
        msg: Some(pb::get_component_files_response::Msg::Done(pb::Done {})),
    }
}

pub fn download_chunk(
    chunk: Vec<u8>,
    offset: u64,
    artifact: Option<BinaryArtifact>,
) -> pb::DownloadBinaryResponse {
    let (total_size, sha256) = match artifact {
        Some(artifact) => (artifact.size_bytes, artifact.sha256),
        None => (0, String::new()),
    };
    pb::DownloadBinaryResponse {
        chunk,
        offset,
        total_size,
        sha256,
    }
}
