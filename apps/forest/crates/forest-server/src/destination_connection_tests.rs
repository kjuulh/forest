use std::collections::HashMap;

use mire::EventStore;
use sqlx::PgPool;
use uuid::Uuid;

use super::*;
use crate::secrets::KeyConfig;

async fn store_with_org() -> (SecretStore, String) {
    let url = std::env::var("DATABASE_URL").expect("DATABASE_URL — see apps/forest/CLAUDE.md");
    let db = PgPool::connect(&url).await.expect("connect");
    let org = format!("conn-{}", Uuid::now_v7().simple());
    sqlx::query("INSERT INTO organisations (id, name) VALUES ($1, $2)")
        .bind(Uuid::now_v7())
        .bind(&org)
        .execute(&db)
        .await
        .unwrap();
    let keys = KeyConfig::Local {
        master_key: zeroize::Zeroizing::new(vec![7u8; 32]),
    };
    (
        SecretStore::new(db.clone(), EventStore::new(db), Some(keys)),
        org,
    )
}

fn target(org: &str) -> Target<'_> {
    Target {
        organisation: org,
        name: "grund-prod",
        environment: "prod",
    }
}

#[tokio::test]
async fn a_referenced_connection_key_reaches_the_backend_as_its_value() {
    let (store, org) = store_with_org().await;
    store
        .set(&org, "provider-token", "bearer-value", "test")
        .await
        .unwrap();
    store
        .set(&org, "grund-token", "grund-value", "test")
        .await
        .unwrap();
    let metadata = HashMap::from([
        (
            "provider_url".to_string(),
            "http://provider.internal".to_string(),
        ),
        (
            "provider_token".to_string(),
            format!("secret://{org}/provider-token"),
        ),
        (
            "grund_token".to_string(),
            format!("secret://{org}/grund-token"),
        ),
    ]);

    let resolved = resolve_connection_keys(&store, &["provider_token"], &target(&org), &metadata)
        .await
        .unwrap();

    assert_eq!(resolved["provider_token"], "bearer-value");
    assert_eq!(resolved["provider_url"], "http://provider.internal");
    // Keys the backend does not connect with stay references; only a release resolves them.
    assert_eq!(
        resolved["grund_token"],
        format!("secret://{org}/grund-token")
    );
    assert_eq!(
        metadata["provider_token"],
        format!("secret://{org}/provider-token")
    );
}

#[tokio::test]
async fn metadata_without_a_referenced_connection_key_is_returned_as_is() {
    let (store, org) = store_with_org().await;
    let metadata = HashMap::from([
        ("provider_token".to_string(), "raw-bearer".to_string()),
        ("grund_token".to_string(), format!("secret://{org}/absent")),
    ]);

    let resolved = resolve_connection_keys(&store, &["provider_token"], &target(&org), &metadata)
        .await
        .unwrap();

    assert_eq!(resolved, metadata);
}

#[tokio::test]
async fn a_missing_connection_secret_fails_with_the_key_it_belongs_to() {
    let (store, org) = store_with_org().await;
    let metadata = HashMap::from([(
        "provider_token".to_string(),
        format!("secret://{org}/absent"),
    )]);

    let err = resolve_connection_keys(&store, &["provider_token"], &target(&org), &metadata)
        .await
        .unwrap_err()
        .to_string();

    assert!(err.contains("provider_token"), "{err}");
    assert!(err.contains("does not exist"), "{err}");
}

#[test]
fn generic_destinations_resolve_their_provider_token_before_describe() {
    assert!(crate::destinations::genericv1::CONNECTION_KEYS.contains(&"provider_token"));
}
