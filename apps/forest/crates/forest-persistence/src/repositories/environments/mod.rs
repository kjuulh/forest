mod error;
mod postgres;
mod records;

pub use error::EnvironmentsError;
pub use postgres::PgEnvironments;
pub use records::{EnvironmentLookup, EnvironmentRecord};

use std::sync::Arc;

use async_trait::async_trait;
use uuid::Uuid;

#[async_trait]
pub trait EnvironmentRepository: Send + Sync {
    async fn create(
        &self,
        organisation: &str,
        name: &str,
        description: Option<&str>,
        sort_order: i32,
    ) -> Result<EnvironmentRecord, EnvironmentsError>;

    async fn get_by_id(&self, id: &Uuid) -> Result<Option<EnvironmentRecord>, EnvironmentsError>;

    async fn get_by_org_name(
        &self,
        organisation: &str,
        name: &str,
    ) -> Result<Option<EnvironmentRecord>, EnvironmentsError>;

    async fn list(&self, organisation: &str) -> Result<Vec<EnvironmentRecord>, EnvironmentsError>;

    async fn update(
        &self,
        id: &Uuid,
        description: Option<&str>,
        sort_order: Option<i32>,
    ) -> Result<EnvironmentRecord, EnvironmentsError>;

    async fn delete(&self, id: &Uuid) -> Result<(), EnvironmentsError>;

    async fn organisation_by_id(&self, id: &Uuid) -> Result<String, EnvironmentsError>;
}

#[derive(Clone)]
pub struct Environments(Arc<dyn EnvironmentRepository>);

impl Environments {
    pub fn new(repository: impl EnvironmentRepository + 'static) -> Self {
        Self(Arc::new(repository))
    }

    pub async fn create(
        &self,
        organisation: &str,
        name: &str,
        description: Option<&str>,
        sort_order: i32,
    ) -> Result<EnvironmentRecord, EnvironmentsError> {
        self.0
            .create(organisation, name, description, sort_order)
            .await
    }

    pub async fn get_by_id(
        &self,
        id: &Uuid,
    ) -> Result<Option<EnvironmentRecord>, EnvironmentsError> {
        self.0.get_by_id(id).await
    }

    pub async fn get_by_org_name(
        &self,
        organisation: &str,
        name: &str,
    ) -> Result<Option<EnvironmentRecord>, EnvironmentsError> {
        self.0.get_by_org_name(organisation, name).await
    }

    pub async fn list(
        &self,
        organisation: &str,
    ) -> Result<Vec<EnvironmentRecord>, EnvironmentsError> {
        self.0.list(organisation).await
    }

    pub async fn update(
        &self,
        id: &Uuid,
        description: Option<&str>,
        sort_order: Option<i32>,
    ) -> Result<EnvironmentRecord, EnvironmentsError> {
        self.0.update(id, description, sort_order).await
    }

    pub async fn delete(&self, id: &Uuid) -> Result<(), EnvironmentsError> {
        self.0.delete(id).await
    }

    pub async fn organisation_by_id(&self, id: &Uuid) -> Result<String, EnvironmentsError> {
        self.0.organisation_by_id(id).await
    }
}
