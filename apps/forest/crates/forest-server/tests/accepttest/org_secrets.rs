use forest_grpc_interface::secret_service_client::SecretServiceClient;
use forest_grpc_interface::*;
use tonic::metadata::MetadataValue;

use crate::accepttest::fixtures::{
    Fixture, RESTRICTED_FIXTURE_SERVICE_ACCOUNT_KEY, fixture, restricted_fixture,
};

const VALUE: &str = "auth_0123456789abcdefSECRET";

fn authed<T>(token: &str, inner: T) -> tonic::Request<T> {
    let mut req = tonic::Request::new(inner);
    let val: MetadataValue<_> = format!("Bearer {token}").parse().expect("valid metadata");
    req.metadata_mut().insert("authorization", val);
    req
}

struct Org {
    fx: Fixture,
    name: String,
    admin: String,
    member: String,
    outsider: String,
}

async fn register(fx: &Fixture) -> (String, String) {
    let r = fx
        .users()
        .register(RegisterRequest {
            username: format!("secrets-{}", uuid::Uuid::now_v7()),
            email: format!("{}@test.com", uuid::Uuid::now_v7()),
            password: "TestPassword123!".into(),
        })
        .await
        .expect("register")
        .into_inner();
    (r.tokens.unwrap().access_token, r.user.unwrap().user_id)
}

async fn an_org() -> Org {
    let fx = fixture().await.unwrap();
    let (admin, _) = register(&fx).await;
    let (member, member_id) = register(&fx).await;
    let (outsider, _) = register(&fx).await;
    let name = format!("secrets-org-{}", uuid::Uuid::now_v7());
    fx.organisations()
        .create_organisation(authed(
            &admin,
            CreateOrganisationRequest { name: name.clone() },
        ))
        .await
        .expect("create org");
    let org_id: uuid::Uuid = sqlx::query_scalar("SELECT id FROM organisations WHERE name = $1")
        .bind(&name)
        .fetch_one(&fx.db)
        .await
        .unwrap();
    fx.organisations()
        .add_member(authed(
            &admin,
            AddMemberRequest {
                organisation_id: org_id.to_string(),
                user_id: member_id,
                role: "member".into(),
            },
        ))
        .await
        .expect("add member");
    Org {
        fx,
        name,
        admin,
        member,
        outsider,
    }
}

impl Org {
    fn client(&self) -> SecretServiceClient<tonic::transport::Channel> {
        SecretServiceClient::new(self.fx.channel.clone())
    }

    async fn set(&self, token: &str, name: &str, value: &str) -> tonic::Result<OrgSecret> {
        self.client()
            .set_secret(authed(
                token,
                SetSecretRequest {
                    organisation: self.name.clone(),
                    name: name.into(),
                    value: value.into(),
                },
            ))
            .await
            .map(|r| r.into_inner().secret.unwrap())
    }

    async fn list(&self, token: &str) -> tonic::Result<Vec<OrgSecret>> {
        self.client()
            .list_secrets(authed(
                token,
                ListSecretsRequest {
                    organisation: self.name.clone(),
                },
            ))
            .await
            .map(|r| r.into_inner().secrets)
    }

    async fn delete(&self, token: &str, name: &str) -> tonic::Result<()> {
        self.client()
            .delete_secret(authed(
                token,
                DeleteSecretRequest {
                    organisation: self.name.clone(),
                    name: name.into(),
                },
            ))
            .await
            .map(|_| ())
    }

    async fn audit(&self) -> Vec<(String, serde_json::Value)> {
        sqlx::query_as(
            "SELECT action, metadata FROM org_events
             WHERE organisation = $1 AND resource_type = 'secret' ORDER BY sequence",
        )
        .bind(&self.name)
        .fetch_all(&self.fx.db)
        .await
        .unwrap()
    }
}

async fn resolve_as(token: &str, org: &str, name: &str) -> tonic::Result<ResolveSecretResponse> {
    let fx = restricted_fixture().await.unwrap();
    SecretServiceClient::new(fx.channel.clone())
        .resolve_secret(authed(
            token,
            ResolveSecretRequest {
                organisation: org.into(),
                name: name.into(),
                purpose: "integration:test/delivery:test".into(),
            },
        ))
        .await
        .map(|r| r.into_inner())
}

#[tokio::test(flavor = "multi_thread")]
async fn an_admin_sets_a_secret_that_is_stored_sealed_and_listed_without_its_value() {
    let org = an_org().await;

    let set = org
        .set(&org.admin, "DASH0_TOKEN", VALUE)
        .await
        .expect("set");
    assert_eq!(set.version, 1);

    let listed = org.list(&org.member).await.expect("a member lists names");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].name, "DASH0_TOKEN");
    assert!(!format!("{listed:?}").contains(VALUE));

    let (ciphertext, wrapped): (Vec<u8>, Vec<u8>) = sqlx::query_as(
        "SELECT ciphertext, wrapped_key FROM org_secret_values WHERE organisation = $1",
    )
    .bind(&org.name)
    .fetch_one(&org.fx.db)
    .await
    .unwrap();
    for stored in [&ciphertext, &wrapped] {
        assert!(!stored.windows(VALUE.len()).any(|w| w == VALUE.as_bytes()));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn only_the_service_account_resolves_a_value_and_each_resolve_is_audited() {
    let org = an_org().await;
    org.set(&org.admin, "DASH0_TOKEN", VALUE).await.unwrap();

    for user in [&org.admin, &org.member, &org.outsider] {
        let err = resolve_as(user, &org.name, "DASH0_TOKEN")
            .await
            .unwrap_err();
        assert_eq!(err.code(), tonic::Code::PermissionDenied, "{err:?}");
    }

    let resolved = resolve_as(
        RESTRICTED_FIXTURE_SERVICE_ACCOUNT_KEY,
        &org.name,
        "DASH0_TOKEN",
    )
    .await
    .expect("service account resolves");
    assert_eq!(resolved.value, VALUE);
    assert_eq!(resolved.version, 1);

    let audit = org.audit().await;
    let actions: Vec<&str> = audit.iter().map(|(a, _)| a.as_str()).collect();
    assert_eq!(actions, ["set", "resolved"]);
    assert_eq!(audit[1].1["purpose"], "integration:test/delivery:test");
    assert!(
        !format!("{audit:?}").contains(VALUE),
        "the audit never holds the value"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_member_who_is_not_an_admin_cannot_set_or_delete() {
    let org = an_org().await;
    org.set(&org.admin, "TOKEN", VALUE).await.unwrap();

    let err = org.set(&org.member, "TOKEN", "replaced").await.unwrap_err();
    assert_eq!(err.code(), tonic::Code::PermissionDenied, "{err:?}");
    let err = org.delete(&org.member, "TOKEN").await.unwrap_err();
    assert_eq!(err.code(), tonic::Code::PermissionDenied, "{err:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn another_organisation_cannot_list_set_or_delete() {
    let org = an_org().await;
    org.set(&org.admin, "TOKEN", VALUE).await.unwrap();

    for result in [
        org.list(&org.outsider).await.map(|_| ()),
        org.set(&org.outsider, "TOKEN", "x").await.map(|_| ()),
        org.delete(&org.outsider, "TOKEN").await,
    ] {
        assert_eq!(result.unwrap_err().code(), tonic::Code::PermissionDenied);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn replacing_a_value_bumps_the_version_and_resolves_the_new_value() {
    let org = an_org().await;
    org.set(&org.admin, "TOKEN", "first").await.unwrap();

    let replaced = org.set(&org.admin, "TOKEN", "second").await.unwrap();
    let resolved = resolve_as(RESTRICTED_FIXTURE_SERVICE_ACCOUNT_KEY, &org.name, "TOKEN")
        .await
        .unwrap();

    assert_eq!(replaced.version, 2);
    assert_eq!((resolved.value.as_str(), resolved.version), ("second", 2));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_deleted_secret_no_longer_resolves() {
    let org = an_org().await;
    org.set(&org.admin, "TOKEN", VALUE).await.unwrap();

    org.delete(&org.admin, "TOKEN").await.expect("delete");

    let err = resolve_as(RESTRICTED_FIXTURE_SERVICE_ACCOUNT_KEY, &org.name, "TOKEN")
        .await
        .unwrap_err();
    assert_eq!(err.code(), tonic::Code::NotFound);
    assert!(org.list(&org.admin).await.unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_sealed_row_copied_into_another_organisation_does_not_resolve() {
    let org = an_org().await;
    let other = an_org().await;
    org.set(&org.admin, "TOKEN", VALUE).await.unwrap();

    sqlx::query(
        "INSERT INTO org_secret_values
            (organisation, name, version, key_provider, key_ref, wrapped_key, nonce, ciphertext, sealed_at)
         SELECT $2, name, version, key_provider, key_ref, wrapped_key, nonce, ciphertext, sealed_at
         FROM org_secret_values WHERE organisation = $1",
    )
    .bind(&org.name)
    .bind(&other.name)
    .execute(&org.fx.db)
    .await
    .unwrap();

    let err = resolve_as(RESTRICTED_FIXTURE_SERVICE_ACCOUNT_KEY, &other.name, "TOKEN")
        .await
        .unwrap_err();
    assert_eq!(err.code(), tonic::Code::Internal, "{err:?}");
    assert!(!err.message().contains(VALUE));
}

#[tokio::test(flavor = "multi_thread")]
async fn names_and_values_are_validated() {
    let org = an_org().await;

    for (name, value) in [("has space", "v"), ("", "v"), ("TOKEN", "")] {
        let err = org.set(&org.admin, name, value).await.unwrap_err();
        assert_eq!(
            err.code(),
            tonic::Code::InvalidArgument,
            "{name:?}: {err:?}"
        );
    }
    let too_big = "x".repeat(forest_server::secrets::MAX_VALUE_BYTES + 1);
    let err = org.set(&org.admin, "TOKEN", &too_big).await.unwrap_err();
    assert_eq!(err.code(), tonic::Code::InvalidArgument);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_without_a_key_provider_refuses_to_store_or_resolve() {
    let fx = fixture().await.unwrap();
    let store =
        forest_server::secrets::SecretStore::new(fx.db.clone(), fx.state.event_store.clone(), None);

    assert!(matches!(
        store.set("any-org", "TOKEN", "v", "test").await,
        Err(forest_server::secrets::SecretError::NotConfigured)
    ));
    assert!(matches!(
        store.resolve("any-org", "TOKEN", "test").await,
        Err(forest_server::secrets::SecretError::NotConfigured)
    ));
}

async fn stored(
    org: &Org,
    name: &str,
) -> (
    Vec<u8>,
    Vec<u8>,
    Vec<u8>,
    i64,
    chrono::DateTime<chrono::Utc>,
) {
    sqlx::query_as(
        "SELECT ciphertext, wrapped_key, nonce, version, sealed_at
         FROM org_secret_values WHERE organisation = $1 AND name = $2",
    )
    .bind(&org.name)
    .bind(name)
    .fetch_one(&org.fx.db)
    .await
    .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn resealing_draws_a_fresh_data_key_and_keeps_the_value_and_version() {
    let org = an_org().await;
    org.set(&org.admin, "TOKEN", VALUE).await.unwrap();
    let before = stored(&org, "TOKEN").await;

    assert!(
        org.fx
            .state
            .secret_store
            .reseal(&org.name, "TOKEN")
            .await
            .unwrap()
    );

    let after = stored(&org, "TOKEN").await;
    assert_ne!(after.0, before.0, "new ciphertext");
    assert_ne!(after.1, before.1, "new wrapped data key");
    assert_ne!(after.2, before.2, "new nonce");
    assert_eq!(after.3, before.3, "same version");
    assert!(after.4 > before.4, "sealed_at moves forward");

    let resolved = resolve_as(RESTRICTED_FIXTURE_SERVICE_ACCOUNT_KEY, &org.name, "TOKEN")
        .await
        .unwrap();
    assert_eq!(resolved.value, VALUE);

    let audit = org.audit().await;
    assert_eq!(audit.iter().filter(|(a, _)| a == "resealed").count(), 1);
    assert!(!format!("{audit:?}").contains(VALUE));
}

#[tokio::test(flavor = "multi_thread")]
async fn rotation_reseals_only_secrets_whose_data_key_is_older_than_the_cutoff() {
    let org = an_org().await;
    org.set(&org.admin, "OLD", "old-value").await.unwrap();
    org.set(&org.admin, "FRESH", "fresh-value").await.unwrap();
    sqlx::query(
        "UPDATE org_secret_values SET sealed_at = now() - interval '120 days'
         WHERE organisation = $1 AND name = 'OLD'",
    )
    .bind(&org.name)
    .execute(&org.fx.db)
    .await
    .unwrap();
    let fresh_before = stored(&org, "FRESH").await;

    org.fx
        .state
        .secret_store
        .reseal_sealed_before(chrono::Utc::now() - chrono::Duration::days(90))
        .await
        .unwrap();

    assert!(stored(&org, "OLD").await.4 > chrono::Utc::now() - chrono::Duration::minutes(1));
    assert_eq!(
        stored(&org, "FRESH").await.1,
        fresh_before.1,
        "a fresh key is left alone"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn resealing_a_missing_secret_reports_nothing_done() {
    let org = an_org().await;
    assert!(
        !org.fx
            .state
            .secret_store
            .reseal(&org.name, "NOPE")
            .await
            .unwrap()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_event_log_holds_no_value_or_key_material_and_a_delete_destroys_the_ciphertext() {
    let org = an_org().await;
    org.set(&org.admin, "TOKEN", VALUE).await.unwrap();
    org.fx
        .state
        .secret_store
        .reseal(&org.name, "TOKEN")
        .await
        .unwrap();
    let (ciphertext, wrapped, ..) = stored(&org, "TOKEN").await;

    org.delete(&org.admin, "TOKEN").await.unwrap();

    let stream = format!("forest-org-secret-{}/TOKEN", org.name);
    let payloads: Vec<String> =
        sqlx::query_scalar("SELECT data::text FROM es_events WHERE stream_id = $1")
            .bind(&stream)
            .fetch_all(&org.fx.db)
            .await
            .unwrap();
    assert_eq!(
        payloads.len(),
        3,
        "set, resealed and deleted are in the log"
    );
    let log = payloads.join("\n");
    assert!(!log.contains(VALUE));
    for field in ["ciphertext", "wrapped", "nonce"] {
        assert!(!log.contains(field), "event log mentions {field}: {log}");
    }
    let _ = (ciphertext, wrapped);

    let remaining: i64 =
        sqlx::query_scalar("SELECT count(*) FROM org_secret_values WHERE organisation = $1")
            .bind(&org.name)
            .fetch_one(&org.fx.db)
            .await
            .unwrap();
    assert_eq!(remaining, 0, "the sealed value is gone, not just hidden");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_secret_recreated_after_deletion_continues_its_version() {
    let org = an_org().await;
    org.set(&org.admin, "TOKEN", "first").await.unwrap();
    org.delete(&org.admin, "TOKEN").await.unwrap();

    let again = org.set(&org.admin, "TOKEN", "second").await.unwrap();

    assert_eq!(
        again.version, 2,
        "a version, and so its AAD binding, is never reused"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_secret_that_cannot_be_resealed_is_deferred_and_does_not_hold_back_the_rest() {
    let org = an_org().await;
    org.set(&org.admin, "BROKEN", "a").await.unwrap();
    org.set(&org.admin, "HEALTHY", "b").await.unwrap();
    sqlx::query(
        "UPDATE org_secret_values
         SET sealed_at = now() - interval '200 days',
             key_ref = CASE WHEN name = 'BROKEN' THEN 'local:0000000000000000' ELSE key_ref END
         WHERE organisation = $1",
    )
    .bind(&org.name)
    .execute(&org.fx.db)
    .await
    .unwrap();

    org.fx
        .state
        .secret_store
        .reseal_sealed_before(chrono::Utc::now() - chrono::Duration::days(90))
        .await
        .unwrap();

    assert!(stored(&org, "HEALTHY").await.4 > chrono::Utc::now() - chrono::Duration::minutes(1));
    let retry_at: Option<chrono::DateTime<chrono::Utc>> = sqlx::query_scalar(
        "SELECT reseal_retry_at FROM org_secret_values WHERE organisation = $1 AND name = 'BROKEN'",
    )
    .bind(&org.name)
    .fetch_one(&org.fx.db)
    .await
    .unwrap();
    assert!(retry_at.unwrap() > chrono::Utc::now() + chrono::Duration::hours(23));
}
