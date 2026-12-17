use std::pin::Pin;

use forest_grpc_interface::{DownloadBinaryRequest, DownloadBinaryResponse};
use forest_grpc_mapping::registry as wire;
use forest_infrastructure::ports::object_store::ByteStream;
use futures::{Stream, StreamExt};
use tonic::{Request, Response, Status};

use super::{BinaryArtifact, BinaryId, BinaryRange, DownloadBinary};

pub type DownloadBinaryStream =
    Pin<Box<dyn Stream<Item = Result<DownloadBinaryResponse, Status>> + Send>>;

impl DownloadBinary {
    pub async fn grpc(
        &self,
        request: Request<DownloadBinaryRequest>,
    ) -> Result<Response<DownloadBinaryStream>, Status> {
        let actor = self.auth.actor(request.extensions())?;
        let req = request.into_inner();
        self.auth
            .require_component_read(&actor, &req.organisation, &req.name)
            .await?;

        let range = match (req.offset, req.length) {
            (0, 0) => BinaryRange::Whole,
            (_, 0) => {
                return Err(Status::invalid_argument(
                    "offset requires a non-zero length",
                ));
            }
            (offset, length) => BinaryRange::Bytes { offset, length },
        };
        let expected_sha256 =
            (!req.expected_sha256.is_empty()).then_some(req.expected_sha256.as_str());

        let id = BinaryId {
            organisation: &req.organisation,
            name: &req.name,
            version: &req.version,
            os: &req.os,
            arch: &req.arch,
        };
        let (artifact, byte_stream) = self
            .handle(&id, range, expected_sha256)
            .await
            .map_err(wire::download_binary_status)?;

        let start = match range {
            BinaryRange::Whole => 0,
            BinaryRange::Bytes { offset, .. } => offset,
        };
        Ok(Response::new(Box::pin(chunked_download(
            byte_stream,
            DOWNLOAD_CHUNK_SIZE,
            start,
            artifact,
        ))))
    }
}

const DOWNLOAD_CHUNK_SIZE: usize = 1024 * 1024;

fn chunked_download(
    bytes: ByteStream,
    chunk_size: usize,
    start: u64,
    artifact: BinaryArtifact,
) -> impl Stream<Item = Result<DownloadBinaryResponse, Status>> + Send {
    struct Cursor {
        bytes: ByteStream,
        buffer: Vec<u8>,
        offset: u64,
        artifact: Option<BinaryArtifact>,
        finished: bool,
    }

    impl Cursor {
        fn message(&mut self, chunk: Vec<u8>) -> DownloadBinaryResponse {
            let offset = self.offset;
            self.offset += chunk.len() as u64;
            wire::download_chunk(chunk, offset, self.artifact.take())
        }
    }

    futures::stream::unfold(
        Cursor {
            bytes,
            buffer: Vec::with_capacity(chunk_size),
            offset: start,
            artifact: Some(artifact),
            finished: false,
        },
        move |mut cursor| async move {
            if cursor.finished {
                return None;
            }
            loop {
                let first = cursor.artifact.is_some();
                if cursor.buffer.len() >= chunk_size || (first && !cursor.buffer.is_empty()) {
                    let cut = cursor.buffer.len().min(chunk_size);
                    let remainder = cursor.buffer.split_off(cut);
                    let chunk = std::mem::replace(&mut cursor.buffer, remainder);
                    let msg = cursor.message(chunk);
                    return Some((Ok(msg), cursor));
                }
                match cursor.bytes.next().await {
                    Some(Ok(part)) => cursor.buffer.extend_from_slice(&part),
                    Some(Err(e)) => {
                        cursor.finished = true;
                        return Some((Err(wire::stream_status(e)), cursor));
                    }
                    None => {
                        cursor.finished = true;
                        if cursor.buffer.is_empty() {
                            return None;
                        }
                        let chunk = std::mem::take(&mut cursor.buffer);
                        let msg = cursor.message(chunk);
                        return Some((Ok(msg), cursor));
                    }
                }
            }
        },
    )
}

#[cfg(test)]
use tonic::Code;

#[cfg(test)]
mod download_chunking_tests;
