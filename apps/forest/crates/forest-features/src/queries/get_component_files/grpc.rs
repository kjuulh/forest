use std::pin::Pin;

use anyhow::Context;
use forest_grpc_interface::{GetComponentFilesRequest, GetComponentFilesResponse};
use forest_grpc_mapping::registry as wire;
use futures::{Stream, StreamExt};
use tonic::{Request, Response, Status};
use uuid::Uuid;

use super::{FileEvent, GetComponentFiles};

pub type ComponentFilesStream =
    Pin<Box<dyn Stream<Item = Result<GetComponentFilesResponse, Status>> + Send>>;

impl GetComponentFiles {
    pub async fn grpc(
        &self,
        request: Request<GetComponentFilesRequest>,
    ) -> Result<Response<ComponentFilesStream>, Status> {
        let actor = self.auth.actor(request.extensions())?;
        let request = request.into_inner();
        let component_id: Uuid = request
            .component_id
            .parse()
            .context("failed to parse uuid")
            .map_err(|e| Status::invalid_argument(e.to_string()))?;

        let (org, name) = self
            .reads
            .get_component_files_identity(component_id)
            .await
            .map_err(wire::file_resolution_status)?
            .ok_or_else(|| Status::not_found("component not found"))?;
        self.auth
            .require_component_read(&actor, &org, &name)
            .await?;

        let stream = self.handle(component_id).map(|event| {
            event
                .map(|event| match event {
                    FileEvent::File { path, contents } => wire::component_file(path, contents),
                    FileEvent::Done => wire::component_files_done(),
                })
                .map_err(wire::internal_status)
        });
        Ok(Response::new(Box::pin(stream)))
    }
}
