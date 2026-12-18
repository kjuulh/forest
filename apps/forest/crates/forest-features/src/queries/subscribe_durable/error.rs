use forest_persistence::repositories::event_subscriptions::EventSubscriptionsError;

#[derive(Debug, thiserror::Error)]
pub enum SubscribeDurableError {
    #[error(transparent)]
    Load(#[from] EventSubscriptionsError),
    #[error("subscription not found")]
    NotFound,
    #[error("subscription is {0}")]
    Inactive(String),
}
