use std::sync::Arc;

use chrono::Utc;
use forest_domain::policies::script::PolicyScriptEvent;
use forest_grpc_interface::policy_script_service_client::PolicyScriptServiceClient;
use forest_grpc_interface::*;
use forest_persistence::projections::policy_scripts::PolicyScriptRows;
use mire::{HandledEvent, RecordedEvent, TransactionalEventHandler};
use tonic::metadata::MetadataValue;

use crate::accepttest::fixtures::{Fixture, fixture};

const SCRIPT: &str = r#"if release.plan == () { require_human("no plan") } else { approve("ok") }"#;
const STRICTER: &str = r#"require_human("always")"#;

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
}

async fn register(fx: &Fixture) -> (String, String) {
    let r = fx
        .users()
        .register(RegisterRequest {
            username: format!("policies-{}", uuid::Uuid::now_v7()),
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
    let name = format!("policies-org-{}", uuid::Uuid::now_v7());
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
    }
}

impl Org {
    fn client(&self) -> PolicyScriptServiceClient<tonic::transport::Channel> {
        PolicyScriptServiceClient::new(self.fx.channel.clone())
    }

    async fn publish(
        &self,
        token: &str,
        name: &str,
        script: &str,
    ) -> tonic::Result<PublishPolicyScriptResponse> {
        self.client()
            .publish_policy_script(authed(
                token,
                PublishPolicyScriptRequest {
                    organisation: self.name.clone(),
                    name: name.into(),
                    script: script.into(),
                },
            ))
            .await
            .map(|r| r.into_inner())
    }

    async fn retire(&self, token: &str, name: &str) -> tonic::Result<PolicyScript> {
        self.client()
            .retire_policy_script(authed(
                token,
                RetirePolicyScriptRequest {
                    organisation: self.name.clone(),
                    name: name.into(),
                },
            ))
            .await
            .map(|r| r.into_inner().policy_script.unwrap())
    }

    async fn list(&self, token: &str) -> tonic::Result<Vec<PolicyScript>> {
        self.client()
            .list_policy_scripts(authed(
                token,
                ListPolicyScriptsRequest {
                    organisation: self.name.clone(),
                },
            ))
            .await
            .map(|r| r.into_inner().policy_scripts)
    }

    async fn get(
        &self,
        token: &str,
        name: &str,
        version: Option<u32>,
    ) -> tonic::Result<GetPolicyScriptResponse> {
        self.client()
            .get_policy_script(authed(
                token,
                GetPolicyScriptRequest {
                    organisation: self.name.clone(),
                    name: name.into(),
                    version,
                },
            ))
            .await
            .map(|r| r.into_inner())
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_admin_publishes_versions_that_members_list_and_read() {
    let org = an_org().await;

    let first = org.publish(&org.admin, "image-only", SCRIPT).await.unwrap();
    assert_eq!((first.version, first.published), (1, true));
    assert_eq!(first.hash.len(), 64);
    let again = org.publish(&org.admin, "image-only", SCRIPT).await.unwrap();
    assert_eq!((again.version, again.published), (1, false));
    assert_eq!(again.hash, first.hash);
    let second = org
        .publish(&org.admin, "image-only", STRICTER)
        .await
        .unwrap();
    assert_eq!(second.version, 2);

    let listed = org.list(&org.member).await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(
        (listed[0].version, listed[0].status.as_str()),
        (2, "active")
    );

    let latest = org.get(&org.member, "image-only", None).await.unwrap();
    assert_eq!(latest.version.unwrap().script, STRICTER);
    let old = org.get(&org.member, "image-only", Some(1)).await.unwrap();
    let old = old.version.unwrap();
    assert_eq!((old.script.as_str(), old.hash), (SCRIPT, first.hash));
    let missing = org
        .get(&org.member, "image-only", Some(3))
        .await
        .unwrap_err();
    assert_eq!(missing.code(), tonic::Code::NotFound);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_script_that_does_not_compile_or_has_a_bad_name_is_refused() {
    let org = an_org().await;

    let err = org
        .publish(&org.admin, "broken", "approve(")
        .await
        .unwrap_err();
    assert_eq!(err.code(), tonic::Code::InvalidArgument, "{err:?}");
    let err = org
        .publish(&org.admin, "Not_Valid", SCRIPT)
        .await
        .unwrap_err();
    assert_eq!(err.code(), tonic::Code::InvalidArgument, "{err:?}");
    assert!(org.list(&org.admin).await.unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_retired_script_stays_readable_and_a_new_publish_continues_its_versions() {
    let org = an_org().await;
    org.publish(&org.admin, "deny-destroys", SCRIPT)
        .await
        .unwrap();

    let retired = org.retire(&org.admin, "deny-destroys").await.unwrap();
    assert_eq!(retired.status, "retired");
    assert!(!retired.retired_by.is_empty());
    let read = org.get(&org.member, "deny-destroys", None).await.unwrap();
    assert_eq!(read.version.unwrap().script, SCRIPT);

    let again = org
        .publish(&org.admin, "deny-destroys", SCRIPT)
        .await
        .unwrap();
    assert_eq!((again.version, again.published), (2, true));
    let listed = org.list(&org.member).await.unwrap();
    assert_eq!(listed[0].status, "active");
    assert!(listed[0].retired_at.is_empty());

    let err = org.retire(&org.admin, "never-published").await.unwrap_err();
    assert_eq!(err.code(), tonic::Code::NotFound);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_member_who_is_not_an_admin_cannot_publish_or_retire() {
    let org = an_org().await;
    org.publish(&org.admin, "image-only", SCRIPT).await.unwrap();

    let err = org
        .publish(&org.member, "image-only", STRICTER)
        .await
        .unwrap_err();
    assert_eq!(err.code(), tonic::Code::PermissionDenied, "{err:?}");
    let err = org.retire(&org.member, "image-only").await.unwrap_err();
    assert_eq!(err.code(), tonic::Code::PermissionDenied, "{err:?}");
    assert_eq!(org.list(&org.member).await.unwrap()[0].version, 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn another_organisation_cannot_read_publish_or_retire() {
    let org = an_org().await;
    let other = an_org().await;
    org.publish(&org.admin, "image-only", SCRIPT).await.unwrap();
    other
        .publish(&other.admin, "image-only", STRICTER)
        .await
        .unwrap();

    for token in [&other.admin, &other.member] {
        for result in [
            org.list(token).await.map(|_| ()),
            org.get(token, "image-only", None).await.map(|_| ()),
            org.publish(token, "image-only", STRICTER).await.map(|_| ()),
            org.retire(token, "image-only").await.map(|_| ()),
        ] {
            assert_eq!(result.unwrap_err().code(), tonic::Code::PermissionDenied);
        }
    }
    let mine = org.get(&org.member, "image-only", None).await.unwrap();
    assert_eq!(mine.version.unwrap().script, SCRIPT);
    let theirs = other.get(&other.member, "image-only", None).await.unwrap();
    assert_eq!(theirs.version.unwrap().script, STRICTER);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_projection_ignores_a_replayed_or_older_event() {
    let org = an_org().await;
    let published = |version: u32, script: &str| PolicyScriptEvent::Published {
        organisation: org.name.clone(),
        name: "replayed".into(),
        version,
        hash: format!("{version:064x}"),
        script: script.into(),
        published_by: "alice".into(),
        at: Utc::now(),
    };
    let mut conn = org.fx.db.acquire().await.unwrap();
    let apply = async |conn: &mut sqlx::PgConnection, stream_version: i64, event| {
        PolicyScriptRows
            .handle(
                HandledEvent {
                    event,
                    recorded: Arc::new(RecordedEvent {
                        global_position: 0,
                        stream_id: format!("forest-policy-script-{}/replayed", org.name),
                        stream_version,
                        event_type: String::new(),
                        data: serde_json::Value::Null,
                        metadata: serde_json::Value::Null,
                        transaction_id: 0,
                        created_at: Utc::now(),
                    }),
                },
                conn,
            )
            .await
            .unwrap()
    };

    apply(&mut conn, 1, published(1, SCRIPT)).await;
    apply(&mut conn, 2, published(2, STRICTER)).await;
    apply(&mut conn, 2, published(2, STRICTER)).await;
    apply(&mut conn, 1, published(1, SCRIPT)).await;
    let retired = PolicyScriptEvent::Retired {
        version: 2,
        retired_by: "alice".into(),
        at: Utc::now(),
    };
    apply(&mut conn, 3, retired).await;
    apply(&mut conn, 2, published(2, STRICTER)).await;

    let listed = org.list(&org.member).await.unwrap();
    assert_eq!(
        (listed[0].version, listed[0].status.as_str()),
        (2, "retired")
    );
    let versions: i64 =
        sqlx::query_scalar("SELECT count(*) FROM policy_script_versions WHERE organisation = $1")
            .bind(&org.name)
            .fetch_one(&org.fx.db)
            .await
            .unwrap();
    assert_eq!(versions, 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_app_token_a_member_minted_cannot_publish_or_retire() {
    use forest_grpc_interface::app_service_client::AppServiceClient;

    let org = an_org().await;
    org.publish(&org.admin, "image-only", SCRIPT).await.unwrap();
    let org_id: uuid::Uuid = sqlx::query_scalar("SELECT id FROM organisations WHERE name = $1")
        .bind(&org.name)
        .fetch_one(&org.fx.db)
        .await
        .unwrap();
    let mut apps = AppServiceClient::new(org.fx.channel.clone());
    let app = apps
        .create_app(authed(
            &org.member,
            CreateAppRequest {
                organisation_id: org_id.to_string(),
                name: format!("ci-{}", uuid::Uuid::now_v7().simple()),
                description: String::new(),
                permissions: vec![],
            },
        ))
        .await
        .expect("a plain member can create an app")
        .into_inner()
        .app
        .expect("app");
    let token = apps
        .create_app_token(authed(
            &org.member,
            CreateAppTokenRequest {
                app_id: app.app_id,
                name: "ci".into(),
                expires_in_seconds: 0,
            },
        ))
        .await
        .expect("and mint a token for it")
        .into_inner()
        .raw_token;

    let err = org
        .publish(&token, "image-only", STRICTER)
        .await
        .unwrap_err();
    assert_eq!(err.code(), tonic::Code::PermissionDenied, "{err:?}");
    let err = org.retire(&token, "image-only").await.unwrap_err();
    assert_eq!(err.code(), tonic::Code::PermissionDenied, "{err:?}");
    assert_eq!(org.list(&org.admin).await.unwrap()[0].version, 1);
}
