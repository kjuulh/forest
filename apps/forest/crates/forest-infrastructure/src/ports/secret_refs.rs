//! Whether a named organisation secret exists, behind a narrow port a feature holds.
//!
//! The secret store itself (KMS crypto, the org-secret aggregate) stays in the server, so a command
//! that only needs to know a referenced credential exists asks this port rather than reaching the
//! store.

use std::sync::Arc;

use async_trait::async_trait;

#[async_trait]
pub trait SecretRefReads: Send + Sync {
    async fn exists(&self, organisation: &str, name: &str) -> anyhow::Result<bool>;
}

#[derive(Clone)]
pub struct SecretRefs(Arc<dyn SecretRefReads>);

impl SecretRefs {
    pub fn new(reads: impl SecretRefReads + 'static) -> Self {
        Self(Arc::new(reads))
    }

    pub async fn exists(&self, organisation: &str, name: &str) -> anyhow::Result<bool> {
        self.0.exists(organisation, name).await
    }
}
