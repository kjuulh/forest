use forest_grpc_interface::{UploadBinaryRequest, UploadBinaryResponse};
use forest_grpc_mapping::registry as wire;
use futures::StreamExt;
use sha2::{Digest, Sha256};
use tonic::{Request, Response, Status, Streaming};

use super::UploadComponentBinary;
use crate::commands::registry_support::RequireUpload;

const MAX_BINARY_UPLOAD_SIZE: usize = 500 * 1024 * 1024;

impl UploadComponentBinary {
    pub async fn grpc(
        &self,
        request: Request<Streaming<UploadBinaryRequest>>,
    ) -> Result<Response<UploadBinaryResponse>, Status> {
        let actor = self.auth.actor(request.extensions())?;
        let mut stream = request.into_inner();
        let metadata = wire::binary_metadata(stream.next().await)?;
        let upload_id = wire::upload_context(&metadata.upload_context)?;
        self.auth
            .require_upload(&self.registry, &actor, upload_id)
            .await?;

        let mut content = Vec::new();
        while let Some(msg) = stream.next().await {
            content.extend_from_slice(&wire::binary_chunk(msg)?);
            if content.len() > MAX_BINARY_UPLOAD_SIZE {
                return Err(Status::invalid_argument(format!(
                    "binary exceeds maximum size of {} bytes",
                    MAX_BINARY_UPLOAD_SIZE
                )));
            }
        }

        let actual_sha256 = hex::encode(Sha256::digest(&content));
        if actual_sha256 != metadata.sha256 {
            return Err(Status::invalid_argument(format!(
                "sha256 mismatch: expected {}, got {}",
                metadata.sha256, actual_sha256
            )));
        }

        let size = self
            .handle(
                upload_id,
                &metadata.os,
                &metadata.arch,
                &metadata.sha256,
                &content,
            )
            .await
            .map_err(wire::internal_status)?;
        Ok(Response::new(wire::binary_uploaded(size)))
    }
}
