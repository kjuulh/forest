#[derive(Debug, thiserror::Error)]
pub enum DownloadBinaryError {
    #[error("binary not found: {0}")]
    NotFound(String),
    #[error("binary {binary} changed: expected sha256 {expected}, registry has {actual}")]
    DigestChanged {
        binary: String,
        expected: String,
        actual: String,
    },
    #[error("range {offset}+{length} is outside {binary} ({size} bytes)")]
    OutOfRange {
        binary: String,
        offset: u64,
        length: u64,
        size: u64,
    },
    #[error(transparent)]
    Other(#[from] anyhow::Error),
}
