use std::{sync::Arc, time::Duration};

use aws_sdk_s3::{Client, config::retry::RetryConfig, primitives::ByteStream};
use bytes::Bytes;
use forest_domain::protected_terraform_state::BlobRef;
use sha2::{Digest, Sha256};
use uuid::Uuid;

const REQUEST_BUDGET: Duration = Duration::from_secs(30);

#[derive(Debug, thiserror::Error)]
pub enum BlobError {
    #[error("state object is unavailable")]
    Unavailable,
    #[error("state object failed integrity verification")]
    Integrity,
}

#[async_trait::async_trait]
pub trait StateBlobPort: Send + Sync {
    async fn stage(&self, scope_id: &str, id: Uuid, sealed: Bytes) -> Result<BlobRef, BlobError>;
    async fn get_verified(&self, scope_id: &str, blob: &BlobRef) -> Result<Bytes, BlobError>;
    async fn abandon_version(&self, scope_id: &str, id: Uuid) -> Result<Option<String>, BlobError>;
    async fn delete_abandoned_version(
        &self,
        scope_id: &str,
        id: Uuid,
        version: &str,
    ) -> Result<(), BlobError>;
}

#[derive(Clone)]
pub struct StateBlobs(Arc<dyn StateBlobPort>);

impl Default for StateBlobs {
    fn default() -> Self {
        Self::with_port(OffStateBlobs)
    }
}

struct OffStateBlobs;

#[async_trait::async_trait]
impl StateBlobPort for OffStateBlobs {
    async fn stage(&self, _: &str, _: Uuid, _: Bytes) -> Result<BlobRef, BlobError> {
        Err(BlobError::Unavailable)
    }

    async fn get_verified(&self, _: &str, _: &BlobRef) -> Result<Bytes, BlobError> {
        Err(BlobError::Unavailable)
    }

    async fn abandon_version(&self, _: &str, _: Uuid) -> Result<Option<String>, BlobError> {
        Err(BlobError::Unavailable)
    }

    async fn delete_abandoned_version(&self, _: &str, _: Uuid, _: &str) -> Result<(), BlobError> {
        Err(BlobError::Unavailable)
    }
}

struct S3StateBlobs {
    client: Client,
    bucket: String,
    max_object_bytes: u64,
}

impl StateBlobs {
    pub fn from_task_role(bucket: String, region: String, max_object_bytes: u64) -> Self {
        let config = aws_sdk_s3::Config::builder()
            .behavior_version(aws_sdk_s3::config::BehaviorVersion::latest())
            .region(aws_sdk_s3::config::Region::new(region))
            .credentials_provider(aws_config::ecs::EcsCredentialsProvider::builder().build())
            .retry_config(RetryConfig::disabled())
            .build();
        Self::new(Client::from_conf(config), bucket, max_object_bytes)
    }

    pub fn new(client: Client, bucket: String, max_object_bytes: u64) -> Self {
        Self::with_port(S3StateBlobs {
            client,
            bucket,
            max_object_bytes,
        })
    }

    pub fn with_port(port: impl StateBlobPort + 'static) -> Self {
        Self(Arc::new(port))
    }

    pub async fn stage(
        &self,
        scope_id: &str,
        id: Uuid,
        sealed: Bytes,
    ) -> Result<BlobRef, BlobError> {
        self.0.stage(scope_id, id, sealed).await
    }

    pub async fn get_verified(&self, scope_id: &str, blob: &BlobRef) -> Result<Bytes, BlobError> {
        self.0.get_verified(scope_id, blob).await
    }

    pub async fn abandon_version(
        &self,
        scope_id: &str,
        id: Uuid,
    ) -> Result<Option<String>, BlobError> {
        self.0.abandon_version(scope_id, id).await
    }

    pub async fn delete_abandoned_version(
        &self,
        scope_id: &str,
        id: Uuid,
        version: &str,
    ) -> Result<(), BlobError> {
        self.0.delete_abandoned_version(scope_id, id, version).await
    }
}

#[async_trait::async_trait]
impl StateBlobPort for S3StateBlobs {
    async fn stage(
        &self,
        scope_id: &str,
        object_id: Uuid,
        sealed: Bytes,
    ) -> Result<BlobRef, BlobError> {
        let ciphertext_bytes = sealed.len() as u64;
        if ciphertext_bytes == 0 || ciphertext_bytes > self.max_object_bytes {
            return Err(BlobError::Integrity);
        }
        let ciphertext_sha256 = Sha256::digest(&sealed).into();
        let key = object_key(scope_id, object_id)?;
        let put = self
            .client
            .put_object()
            .bucket(&self.bucket)
            .key(&key)
            .if_none_match("*")
            .body(ByteStream::from(sealed))
            .send();
        let version_id = match tokio::time::timeout(REQUEST_BUDGET, put).await {
            Ok(Ok(out)) => exact_version(out.version_id())?.to_owned(),
            Ok(Err(err))
                if err.as_service_error().is_some_and(|service| {
                    use aws_sdk_s3::error::ProvideErrorMetadata as _;
                    !matches!(
                        service.code(),
                        Some(
                            "PreconditionFailed"
                                | "ConditionalRequestConflict"
                                | "InternalError"
                                | "ServiceUnavailable"
                                | "SlowDown"
                                | "RequestTimeout"
                        )
                    )
                }) =>
            {
                return Err(BlobError::Unavailable);
            }
            _ => self
                .attempt_version(&key)
                .await?
                .ok_or(BlobError::Unavailable)?,
        };
        let blob = BlobRef {
            opaque_object_id: object_id,
            version_id,
            ciphertext_sha256,
            ciphertext_bytes,
        };
        self.verify::<false>(scope_id, &blob).await?;
        Ok(blob)
    }

    async fn get_verified(&self, scope_id: &str, blob: &BlobRef) -> Result<Bytes, BlobError> {
        self.verify::<true>(scope_id, blob).await
    }

    async fn abandon_version(&self, scope_id: &str, id: Uuid) -> Result<Option<String>, BlobError> {
        let key = object_key(scope_id, id)?;
        self.attempt_version(&key).await
    }

    async fn delete_abandoned_version(
        &self,
        scope_id: &str,
        id: Uuid,
        version: &str,
    ) -> Result<(), BlobError> {
        let key = object_key(scope_id, id)?;
        let version = exact_version(Some(version))?;
        tokio::time::timeout(
            REQUEST_BUDGET,
            self.client
                .delete_object()
                .bucket(&self.bucket)
                .key(key)
                .version_id(version)
                .send(),
        )
        .await
        .map_err(|_| BlobError::Unavailable)?
        .map_err(|_| BlobError::Unavailable)?;
        Ok(())
    }
}

impl S3StateBlobs {
    async fn verify<const KEEP: bool>(
        &self,
        scope_id: &str,
        blob: &BlobRef,
    ) -> Result<Bytes, BlobError> {
        if blob.ciphertext_bytes == 0 || blob.ciphertext_bytes > self.max_object_bytes {
            return Err(BlobError::Integrity);
        }
        let len = usize::try_from(blob.ciphertext_bytes).map_err(|_| BlobError::Integrity)?;
        let key = object_key(scope_id, blob.opaque_object_id)?;
        let version = exact_version(Some(&blob.version_id))?;
        tokio::time::timeout(REQUEST_BUDGET, async {
            let out = self.get_exact(key, version, len).await?;
            verify_body::<KEEP>(out, len, blob.ciphertext_sha256).await
        })
        .await
        .map_err(|_| BlobError::Unavailable)?
    }

    async fn get_exact(
        &self,
        key: String,
        version: &str,
        len: usize,
    ) -> Result<ByteStream, BlobError> {
        use aws_sdk_s3::error::ProvideErrorMetadata;
        let out = self
            .client
            .get_object()
            .bucket(&self.bucket)
            .key(key)
            .version_id(version)
            .send()
            .await
            .map_err(|err| {
                let code = err.as_service_error().and_then(ProvideErrorMetadata::code);
                let not_found = err
                    .raw_response()
                    .is_some_and(|out| out.status().as_u16() == 404);
                match (code, not_found) {
                    (Some("NoSuchKey" | "NoSuchVersion" | "NotFound"), _) | (_, true) => {
                        BlobError::Integrity
                    }
                    _ => BlobError::Unavailable,
                }
            })?;
        if out.version_id() != Some(version)
            || out.content_length().and_then(|n| usize::try_from(n).ok()) != Some(len)
        {
            return Err(BlobError::Integrity);
        }
        Ok(out.body)
    }

    async fn attempt_version(&self, key: &str) -> Result<Option<String>, BlobError> {
        let head = self
            .client
            .head_object()
            .bucket(&self.bucket)
            .key(key)
            .send();
        match tokio::time::timeout(REQUEST_BUDGET, head).await {
            Ok(Ok(head)) => Ok(Some(exact_version(head.version_id())?.to_owned())),
            Ok(Err(err)) if err.as_service_error().is_some_and(|e| e.is_not_found()) => Ok(None),
            _ => Err(BlobError::Unavailable),
        }
    }
}

async fn verify_body<const KEEP: bool>(
    mut body: ByteStream,
    len: usize,
    expected: [u8; 32],
) -> Result<Bytes, BlobError> {
    let mut digest = Sha256::new();
    let mut remaining = len;
    let mut bytes = if KEEP {
        Vec::with_capacity(len)
    } else {
        Vec::new()
    };
    while let Some(chunk) = body.try_next().await.map_err(|_| BlobError::Unavailable)? {
        remaining = remaining
            .checked_sub(chunk.len())
            .ok_or(BlobError::Integrity)?;
        digest.update(&chunk);
        if KEEP {
            bytes.extend_from_slice(&chunk);
        }
    }
    let digest: [u8; 32] = digest.finalize().into();
    if remaining != 0 || digest != expected {
        return Err(BlobError::Integrity);
    }
    Ok(Bytes::from(bytes))
}

fn exact_version(version: Option<&str>) -> Result<&str, BlobError> {
    version
        .filter(|s| !s.is_empty() && *s != "null" && s.len() <= 1024)
        .ok_or(BlobError::Integrity)
}

fn object_key(scope_id: &str, id: Uuid) -> Result<String, BlobError> {
    if scope_id.len() != 64
        || !scope_id
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        return Err(BlobError::Integrity);
    }
    Ok(format!("state/v2/{scope_id}/{id}"))
}
