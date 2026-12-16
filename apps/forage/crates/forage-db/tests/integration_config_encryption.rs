use std::collections::HashMap;

use forage_core::integrations::{
    CreateIntegrationInput, IntegrationConfig, IntegrationStore, IntegrationType,
};
use forage_db::config_crypto::{StoredFormat, xor};
use forage_db::{IntegrationKeys, LocalKey, PgIntegrationStore, Sealer};
use zeroize::Zeroizing;

const LOCAL: &[u8] = b"independent-local-config-key-0123456789";
const LEGACY: &[u8] = b"legacy-xor-key-exposed-by-old-rows-0123";
const SIGNING: &str = "fake-webhook-signing-secret";

static MIGRATED: tokio::sync::OnceCell<()> = tokio::sync::OnceCell::const_new();
static RESEAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn pool() -> Option<sqlx::PgPool> {
    let url = std::env::var("FORAGE_TEST_DATABASE_URL").ok()?;
    MIGRATED
        .get_or_init(|| async {
            let pool = sqlx::PgPool::connect(&url).await.expect("connect");
            forage_db::migrate(&pool).await.expect("migrate");
            pool.close().await;
        })
        .await;
    Some(sqlx::PgPool::connect(&url).await.expect("connect"))
}

fn store(pool: &sqlx::PgPool, legacy: bool) -> PgIntegrationStore {
    PgIntegrationStore::new(
        pool.clone(),
        IntegrationKeys::new(
            Sealer::Local(LocalKey::from_config(LOCAL).unwrap()),
            None,
            legacy.then(|| Zeroizing::new(LEGACY.to_vec())),
        ),
    )
}

fn webhook() -> IntegrationConfig {
    IntegrationConfig::Webhook {
        url: "https://example.invalid/hook".into(),
        secret: Some(SIGNING.into()),
        headers: HashMap::new(),
    }
}

async fn stored(pool: &sqlx::PgPool, id: &str) -> Vec<u8> {
    sqlx::query_scalar("SELECT config_encrypted FROM integrations WHERE id = $1::uuid")
        .bind(id)
        .fetch_one(pool)
        .await
        .unwrap()
}

async fn overwrite(pool: &sqlx::PgPool, id: &str, bytes: &[u8]) {
    sqlx::query("UPDATE integrations SET config_encrypted = $1 WHERE id = $2::uuid")
        .bind(bytes)
        .bind(id)
        .execute(pool)
        .await
        .unwrap();
}

fn contains(haystack: &[u8], needle: &str) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle.as_bytes())
}

async fn create(pool: &sqlx::PgPool, org: &str) -> String {
    store(pool, false)
        .create_integration(&CreateIntegrationInput {
            organisation: org.into(),
            integration_type: IntegrationType::Webhook,
            name: format!("hook-{}", uuid::Uuid::new_v4()),
            config: webhook(),
            created_by: "u".into(),
        })
        .await
        .unwrap()
        .id
}

fn has_signing_secret(config: &IntegrationConfig) -> bool {
    matches!(config, IntegrationConfig::Webhook { secret: Some(s), .. } if s == SIGNING)
}

#[tokio::test]
async fn a_new_config_is_sealed_and_reads_back() {
    let Some(pool) = pool().await else { return };
    let org = format!("org-{}", uuid::Uuid::new_v4());
    let id = create(&pool, &org).await;

    let bytes = stored(&pool, &id).await;
    assert_eq!(IntegrationKeys::format_of(&bytes), StoredFormat::Local);
    assert!(!contains(&bytes, SIGNING));
    assert!(!contains(&bytes, "example.invalid"));

    let read = store(&pool, false).get_integration(&org, &id).await.unwrap();
    assert!(has_signing_secret(&read.config));
}

#[tokio::test]
async fn a_legacy_xor_row_is_resealed_with_the_independent_key() {
    let Some(pool) = pool().await else { return };
    let _reseal = RESEAL.lock().await;
    let org = format!("org-{}", uuid::Uuid::new_v4());
    let id = create(&pool, &org).await;
    overwrite(&pool, &id, &xor(&serde_json::to_vec(&webhook()).unwrap(), LEGACY)).await;

    let report = store(&pool, true).reseal_configs().await.unwrap();
    assert!(report.resealed >= 1);

    let bytes = stored(&pool, &id).await;
    assert_eq!(IntegrationKeys::format_of(&bytes), StoredFormat::Local);
    assert!(!contains(&bytes, SIGNING));
    let read = store(&pool, false).get_integration(&org, &id).await.unwrap();
    assert!(has_signing_secret(&read.config), "readable without the legacy key");

    store(&pool, true).reseal_configs().await.unwrap();
    assert_eq!(stored(&pool, &id).await, bytes, "a sealed row is left alone");
}

#[tokio::test]
async fn without_the_legacy_key_a_legacy_row_is_counted_as_remaining() {
    let Some(pool) = pool().await else { return };
    let _reseal = RESEAL.lock().await;
    let org = format!("org-{}", uuid::Uuid::new_v4());
    let id = create(&pool, &org).await;
    let legacy = xor(&serde_json::to_vec(&webhook()).unwrap(), LEGACY);
    overwrite(&pool, &id, &legacy).await;

    let report = store(&pool, false).reseal_configs().await.unwrap();

    assert!(report.legacy_remaining >= 1);
    assert_eq!(stored(&pool, &id).await, legacy, "left untouched");
    sqlx::query("DELETE FROM integrations WHERE id = $1::uuid")
        .bind(&id)
        .execute(&pool)
        .await
        .unwrap();
}

#[tokio::test]
async fn one_unreadable_row_does_not_hide_the_others() {
    let Some(pool) = pool().await else { return };
    let org = format!("org-{}", uuid::Uuid::new_v4());
    let good = create(&pool, &org).await;
    let bad = create(&pool, &org).await;
    let source = stored(&pool, &good).await;
    overwrite(&pool, &bad, &source).await;

    let listed = store(&pool, false).list_integrations(&org).await.unwrap();

    let ids: Vec<&str> = listed.iter().map(|i| i.id.as_str()).collect();
    assert_eq!(ids, [good.as_str()]);
    let err = store(&pool, false).get_integration(&org, &bad).await.unwrap_err();
    assert!(!err.to_string().contains(SIGNING), "{err}");
}
