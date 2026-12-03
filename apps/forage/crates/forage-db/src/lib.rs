pub mod config_crypto;
mod event_deliveries;
mod integrations;
mod magic_link;
mod oauth_state;
mod profile_pictures;
mod sessions;

pub use event_deliveries::{PgEventDeliveryStore, project as project_event_delivery};
pub use config_crypto::{ConfigCryptoError, IntegrationKeys, KmsWrapper, LocalKey, Sealer};
pub use integrations::{PgIntegrationStore, ResealReport};
pub use magic_link::PgMagicLinkStore;
pub use oauth_state::PgOAuthStateStore;
pub use profile_pictures::{PgProfilePictureStore, ProfilePicture};
pub use sessions::PgSessionStore;
pub use sqlx::PgPool;

pub async fn migrate(pool: &PgPool) -> Result<(), sqlx::migrate::MigrateError> {
    sqlx::migrate!("src/migrations").run(pool).await
}

/// The event store forage persists aggregates in, migrated. Run before
/// serving traffic.
pub async fn event_store(pool: &PgPool) -> Result<mire::EventStore, mire::EventStoreError> {
    let events = mire::EventStore::new(pool.clone());
    events.migrate().await?;
    Ok(events)
}
