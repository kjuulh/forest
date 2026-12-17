mod error;
mod postgres;
mod records;

pub use error::MetadataError;
pub use postgres::PgDestinations;
pub use records::DestinationRecord;

use std::sync::Arc;

use anyhow::Context;
use async_trait::async_trait;
use forest_domain::destinations::{CreateDestinationParams, Destination};
use uuid::Uuid;

#[async_trait]
pub trait DestinationsReadModel: Send + Sync {
    async fn get(&self, id: &Uuid) -> anyhow::Result<Option<Destination>>;
    async fn get_by_name(
        &self,
        organisation: &str,
        name: &str,
    ) -> anyhow::Result<Option<DestinationRecord>>;
    async fn list(&self, organisation: &str) -> anyhow::Result<Vec<Destination>>;
    async fn environment_id(&self, organisation: &str, environment: &str) -> anyhow::Result<Uuid>;
    async fn lookup_seed(
        &self,
        organisation: &str,
        name: &str,
    ) -> anyhow::Result<Option<(Uuid, CreateDestinationParams)>>;
}

#[derive(Clone)]
pub struct Destinations(Arc<dyn DestinationsReadModel>);

impl Destinations {
    pub fn new(read_model: impl DestinationsReadModel + 'static) -> Self {
        Self(Arc::new(read_model))
    }

    pub async fn get(&self, id: &Uuid) -> anyhow::Result<Option<Destination>> {
        self.0.get(id).await
    }

    pub async fn get_by_name(
        &self,
        organisation: &str,
        name: &str,
    ) -> anyhow::Result<Option<DestinationRecord>> {
        self.0.get_by_name(organisation, name).await
    }

    pub async fn metadata_value(
        &self,
        organisation: &str,
        name: &str,
        key: &str,
    ) -> Result<String, MetadataError> {
        let mut record = self
            .get_by_name(organisation, name)
            .await
            .context("get destination")?
            .ok_or(MetadataError::MissingDestination)?;
        record
            .metadata
            .remove(key)
            .ok_or_else(|| MetadataError::MissingKey(key.to_owned()))
    }

    pub async fn list(&self, organisation: &str) -> anyhow::Result<Vec<Destination>> {
        self.0.list(organisation).await
    }

    pub async fn environment_id(
        &self,
        organisation: &str,
        environment: &str,
    ) -> anyhow::Result<Uuid> {
        self.0.environment_id(organisation, environment).await
    }

    pub async fn lookup_seed(
        &self,
        organisation: &str,
        name: &str,
    ) -> anyhow::Result<Option<(Uuid, CreateDestinationParams)>> {
        self.0.lookup_seed(organisation, name).await
    }
}
