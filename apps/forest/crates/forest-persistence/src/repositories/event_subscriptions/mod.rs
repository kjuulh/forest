mod error;
mod postgres;
mod records;

pub use error::EventSubscriptionsError;
pub use postgres::PgEventSubscriptions;
pub use records::{CreateSubscriptionParams, SubscriptionRecord, UpdateSubscriptionParams};

use std::sync::Arc;

use async_trait::async_trait;

#[async_trait]
pub trait EventSubscriptionRepository: Send + Sync {
    async fn create(
        &self,
        params: CreateSubscriptionParams,
    ) -> Result<SubscriptionRecord, EventSubscriptionsError>;

    async fn get(
        &self,
        organisation: &str,
        name: &str,
    ) -> Result<Option<SubscriptionRecord>, EventSubscriptionsError>;

    async fn list(
        &self,
        organisation: &str,
    ) -> Result<Vec<SubscriptionRecord>, EventSubscriptionsError>;

    async fn update(
        &self,
        organisation: &str,
        name: &str,
        params: UpdateSubscriptionParams,
    ) -> Result<SubscriptionRecord, EventSubscriptionsError>;

    async fn delete(&self, organisation: &str, name: &str) -> Result<(), EventSubscriptionsError>;

    async fn acknowledge(
        &self,
        organisation: &str,
        name: &str,
        sequence: i64,
    ) -> Result<i64, EventSubscriptionsError>;
}

#[derive(Clone)]
pub struct EventSubscriptions(Arc<dyn EventSubscriptionRepository>);

impl EventSubscriptions {
    pub fn new(repository: impl EventSubscriptionRepository + 'static) -> Self {
        Self(Arc::new(repository))
    }

    pub async fn create(
        &self,
        params: CreateSubscriptionParams,
    ) -> Result<SubscriptionRecord, EventSubscriptionsError> {
        self.0.create(params).await
    }

    pub async fn get(
        &self,
        organisation: &str,
        name: &str,
    ) -> Result<Option<SubscriptionRecord>, EventSubscriptionsError> {
        self.0.get(organisation, name).await
    }

    pub async fn list(
        &self,
        organisation: &str,
    ) -> Result<Vec<SubscriptionRecord>, EventSubscriptionsError> {
        self.0.list(organisation).await
    }

    pub async fn update(
        &self,
        organisation: &str,
        name: &str,
        params: UpdateSubscriptionParams,
    ) -> Result<SubscriptionRecord, EventSubscriptionsError> {
        self.0.update(organisation, name, params).await
    }

    pub async fn delete(
        &self,
        organisation: &str,
        name: &str,
    ) -> Result<(), EventSubscriptionsError> {
        self.0.delete(organisation, name).await
    }

    pub async fn acknowledge(
        &self,
        organisation: &str,
        name: &str,
        sequence: i64,
    ) -> Result<i64, EventSubscriptionsError> {
        self.0.acknowledge(organisation, name, sequence).await
    }
}
