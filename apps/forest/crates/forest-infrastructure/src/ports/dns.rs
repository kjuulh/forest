use std::sync::Arc;

#[async_trait::async_trait]
pub trait DnsResolver: Send + Sync {
    async fn lookup_txt(&self, name: &str) -> anyhow::Result<Vec<String>>;
}

#[derive(Clone)]
pub struct Dns(Arc<dyn DnsResolver>);

impl Dns {
    pub fn new(resolver: Arc<dyn DnsResolver>) -> Self {
        Self(resolver)
    }

    pub async fn lookup_txt(&self, name: &str) -> anyhow::Result<Vec<String>> {
        self.0.lookup_txt(name).await
    }
}
