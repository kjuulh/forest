use std::sync::Arc;

use async_trait::async_trait;

use super::object_store::ObjectStore;

#[async_trait]
pub trait ArtifactObjectStorage: Send + Sync {
    async fn get(&self, key: &str) -> anyhow::Result<Vec<u8>>;
    async fn put(&self, key: &str, content: &[u8]) -> anyhow::Result<()>;
    async fn delete(&self, key: &str) -> anyhow::Result<()>;
}

#[derive(Clone)]
pub struct ArtifactObjects(Arc<dyn ArtifactObjectStorage>);

impl ArtifactObjects {
    pub fn new(storage: impl ArtifactObjectStorage + 'static) -> Self {
        Self(Arc::new(storage))
    }

    pub async fn get(&self, key: &str) -> anyhow::Result<Vec<u8>> {
        self.0.get(key).await
    }

    pub async fn put(&self, key: &str, content: &[u8]) -> anyhow::Result<()> {
        self.0.put(key, content).await
    }

    pub async fn delete(&self, key: &str) -> anyhow::Result<()> {
        self.0.delete(key).await
    }
}

#[async_trait]
impl ArtifactObjectStorage for ObjectStore {
    async fn get(&self, key: &str) -> anyhow::Result<Vec<u8>> {
        self.get(key).await
    }

    async fn put(&self, key: &str, content: &[u8]) -> anyhow::Result<()> {
        self.put(key, content).await
    }

    async fn delete(&self, key: &str) -> anyhow::Result<()> {
        self.delete(key).await
    }
}
