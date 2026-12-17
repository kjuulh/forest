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

pub struct DestinationSecret {
    pub version: i64,
    pub restricted: bool,
}

pub type SecretStatus = tonic::Status;

#[async_trait]
pub trait DestinationSecretStore: Send + Sync {
    fn validate_name(&self, name: &str) -> Result<(), SecretStatus>;
    async fn get(
        &self,
        organisation: &str,
        name: &str,
    ) -> Result<Option<DestinationSecret>, SecretStatus>;
    async fn set(
        &self,
        organisation: &str,
        name: &str,
        value: &str,
        by: &str,
    ) -> Result<i64, SecretStatus>;
}

#[derive(Clone)]
pub struct DestinationSecrets(Arc<dyn DestinationSecretStore>);

impl DestinationSecrets {
    pub fn new(store: impl DestinationSecretStore + 'static) -> Self {
        Self(Arc::new(store))
    }

    pub fn validate_name(&self, name: &str) -> Result<(), SecretStatus> {
        self.0.validate_name(name)
    }

    pub async fn get(
        &self,
        organisation: &str,
        name: &str,
    ) -> Result<Option<DestinationSecret>, SecretStatus> {
        self.0.get(organisation, name).await
    }

    pub async fn set(
        &self,
        organisation: &str,
        name: &str,
        value: &str,
        by: &str,
    ) -> Result<i64, SecretStatus> {
        self.0.set(organisation, name, value, by).await
    }
}
