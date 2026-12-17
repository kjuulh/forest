mod grpc;

pub use forest_persistence::repositories::registry::{
    BinaryArtifact, BinaryId, BinaryRange, DownloadBinaryError,
};
pub use grpc::DownloadBinaryStream;

use anyhow::Context;
use forest_infrastructure::{
    ports::object_store::{ByteStream, ObjectStore},
    runtime::authorize::Authorizer,
};
use forest_persistence::repositories::registry::RegistryReads;

#[derive(Clone)]
pub struct DownloadBinary {
    reads: RegistryReads,
    objects: ObjectStore,
    auth: Authorizer,
}

impl DownloadBinary {
    pub fn new(reads: RegistryReads, objects: ObjectStore, auth: Authorizer) -> Self {
        Self {
            reads,
            objects,
            auth,
        }
    }

    pub async fn handle(
        &self,
        id: &BinaryId<'_>,
        range: BinaryRange,
        expected_sha256: Option<&str>,
    ) -> Result<(BinaryArtifact, ByteStream), DownloadBinaryError> {
        let BinaryId {
            organisation,
            name,
            version,
            os,
            arch,
        } = *id;
        let row = self.reads.binary(id).await?;

        let what = || format!("{organisation}/{name}@{version} ({os}/{arch})");
        let Some((Some(s3_key), sha256, size_bytes)) = row else {
            return Err(DownloadBinaryError::NotFound(what()));
        };
        let bare = |s: &str| s.strip_prefix("sha256:").unwrap_or(s).to_ascii_lowercase();
        let artifact = BinaryArtifact {
            sha256: bare(&sha256),
            size_bytes: u64::try_from(size_bytes).context("negative artifact size")?,
        };

        if let Some(want) = expected_sha256
            && bare(want) != artifact.sha256
        {
            return Err(DownloadBinaryError::DigestChanged {
                binary: what(),
                expected: want.to_string(),
                actual: artifact.sha256,
            });
        }

        let stream = match range.clamp_to(artifact.size_bytes) {
            Some(BinaryRange::Whole) => self.objects.get_stream(&s3_key).await,
            Some(BinaryRange::Bytes { offset, length }) => {
                self.objects.get_range_stream(&s3_key, offset, length).await
            }
            None => {
                let BinaryRange::Bytes { offset, length } = range else {
                    unreachable!("a whole-binary request always clamps");
                };
                return Err(DownloadBinaryError::OutOfRange {
                    binary: what(),
                    offset,
                    length,
                    size: artifact.size_bytes,
                });
            }
        }
        .with_context(|| format!("stream binary from S3: {}", what()))?;

        Ok((artifact, stream))
    }
}
