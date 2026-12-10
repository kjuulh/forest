use forest_grpc_interface::*;
use tonic::metadata::MetadataValue;

use forest_grpc_interface::app_service_client::AppServiceClient;
use forest_grpc_interface::event_service_client::EventServiceClient;
use forest_grpc_interface::event_subscription_service_client::EventSubscriptionServiceClient;

use crate::accepttest::fixtures::{Fixture, GivenReleaseFlow, WhenReleaseFlow, testcase};
use crate::accepttest::release_flow::ReleaseFlowData;

fn authed<T>(token: &str, inner: T) -> tonic::Request<T> {
    let mut req = tonic::Request::new(inner);
    let val: MetadataValue<_> = format!("Bearer {token}").parse().expect("valid metadata");
    req.metadata_mut().insert("authorization", val);
    req
}

struct Member {
    token: String,
    organisation: String,
}

async fn a_member_of_a_new_organisation(fixture: &Fixture) -> Member {
    let token = fixture
        .users()
        .register(RegisterRequest {
            username: format!("member-{}", uuid::Uuid::now_v7()),
            email: format!("member-{}@test.com", uuid::Uuid::now_v7()),
            password: "TestPassword123!".into(),
        })
        .await
        .expect("register")
        .into_inner()
        .tokens
        .expect("tokens")
        .access_token;
    let organisation = format!("stream-org-{}", uuid::Uuid::now_v7());
    fixture
        .organisations()
        .create_organisation(authed(
            &token,
            CreateOrganisationRequest {
                name: organisation.clone(),
            },
        ))
        .await
        .expect("create organisation");
    Member {
        token,
        organisation,
    }
}

async fn an_app_token(fixture: &Fixture, owner: &Member) -> String {
    let org_id: uuid::Uuid = sqlx::query_scalar("SELECT id FROM organisations WHERE name = $1")
        .bind(&owner.organisation)
        .fetch_one(&fixture.db)
        .await
        .expect("org id");
    let mut apps = AppServiceClient::new(fixture.channel.clone());
    let app = apps
        .create_app(authed(
            &owner.token,
            CreateAppRequest {
                organisation_id: org_id.to_string(),
                name: format!("stream-app-{}", uuid::Uuid::now_v7().simple()),
                description: String::new(),
                permissions: vec![],
            },
        ))
        .await
        .expect("create app")
        .into_inner()
        .app
        .expect("app");
    apps.create_app_token(authed(
        &owner.token,
        CreateAppTokenRequest {
            app_id: app.app_id,
            name: "stream".into(),
            expires_in_seconds: 0,
        },
    ))
    .await
    .expect("app token")
    .into_inner()
    .raw_token
}

async fn an_organisation_with_a_release() -> (Fixture, Member) {
    let (given, when, _then) = testcase::<ReleaseFlowData>().await.unwrap();
    let suffix = uuid::Uuid::now_v7();
    let env = format!("accept-env-{suffix}");
    given
        .a_registered_user()
        .await
        .an_organisation(&format!("test-org-{suffix}"))
        .await
        .an_environment(&env)
        .await
        .a_destination(&format!("accept-dest-{suffix}"), &env)
        .await
        .an_uploaded_artifact()
        .await
        .an_annotated_release()
        .await;
    let when = when.release_is_triggered().await.expect("release");
    let data = when.data();
    (
        when.fixture().clone(),
        Member {
            token: data.auth_token.clone(),
            organisation: data.organisation.clone(),
        },
    )
}

async fn a_durable_subscription(fixture: &Fixture, owner: &Member) -> String {
    let name = format!("sub-{}", uuid::Uuid::now_v7().simple());
    EventSubscriptionServiceClient::new(fixture.channel.clone())
        .create_event_subscription(authed(
            &owner.token,
            CreateEventSubscriptionRequest {
                organisation: owner.organisation.clone(),
                name: name.clone(),
                resource_types: vec![],
                actions: vec![],
                projects: vec![],
                from_latest: false,
            },
        ))
        .await
        .expect("create subscription");
    name
}

#[tokio::test(flavor = "multi_thread")]
async fn a_member_subscribes_to_their_organisations_events() {
    let (fx, owner) = an_organisation_with_a_release().await;
    let mut events = EventServiceClient::new(fx.channel.clone());

    events
        .subscribe(authed(
            &owner.token,
            SubscribeEventsRequest {
                organisation: owner.organisation.clone(),
                since_sequence: 1,
                ..Default::default()
            },
        ))
        .await
        .expect("a member may subscribe");
}

#[tokio::test(flavor = "multi_thread")]
async fn another_organisation_cannot_read_or_move_the_event_stream() {
    let (fx, owner) = an_organisation_with_a_release().await;
    let subscription = a_durable_subscription(&fx, &owner).await;
    let other = a_member_of_a_new_organisation(&fx).await;
    let app_token = an_app_token(&fx, &other).await;
    let mut events = EventServiceClient::new(fx.channel.clone());

    for token in [&other.token, &app_token] {
        let err = events
            .subscribe(authed(
                token,
                SubscribeEventsRequest {
                    organisation: owner.organisation.clone(),
                    since_sequence: 1,
                    ..Default::default()
                },
            ))
            .await
            .expect_err("another org must not replay the event log");
        assert_eq!(err.code(), tonic::Code::PermissionDenied, "{err:?}");

        let err = events
            .subscribe_durable(authed(
                token,
                SubscribeDurableRequest {
                    organisation: owner.organisation.clone(),
                    subscription_name: subscription.clone(),
                },
            ))
            .await
            .expect_err("another org must not read a durable subscription");
        assert_eq!(err.code(), tonic::Code::PermissionDenied, "{err:?}");

        let err = events
            .acknowledge_events(authed(
                token,
                AcknowledgeEventsRequest {
                    organisation: owner.organisation.clone(),
                    subscription_name: subscription.clone(),
                    sequence: i64::MAX / 2,
                },
            ))
            .await
            .expect_err("another org must not move the cursor");
        assert_eq!(err.code(), tonic::Code::PermissionDenied, "{err:?}");

        let err = events
            .list_integration_events(authed(
                token,
                ListIntegrationEventsRequest {
                    organisation: owner.organisation.clone(),
                    ..Default::default()
                },
            ))
            .await
            .expect_err("another org must not read the integration events");
        assert_eq!(err.code(), tonic::Code::PermissionDenied, "{err:?}");
    }

    let cursor: i64 = sqlx::query_scalar(
        "SELECT cursor FROM event_subscriptions WHERE organisation = $1 AND name = $2",
    )
    .bind(&owner.organisation)
    .bind(&subscription)
    .fetch_one(&fx.db)
    .await
    .expect("cursor");
    assert_eq!(cursor, 0, "the refused acknowledgement must not move it");
}

async fn list_notifications(
    fx: &Fixture,
    token: &str,
    organisation: Option<String>,
) -> tonic::Result<Vec<Notification>> {
    fx.notifications()
        .list_notifications(authed(
            token,
            ListNotificationsRequest {
                page_size: 500,
                page_token: String::new(),
                organisation,
                project: None,
            },
        ))
        .await
        .map(|r| r.into_inner().notifications)
}

#[tokio::test(flavor = "multi_thread")]
async fn an_app_reads_only_its_own_organisations_notifications() {
    let (fx, owner) = an_organisation_with_a_release().await;
    let own_app = an_app_token(&fx, &owner).await;
    let other = a_member_of_a_new_organisation(&fx).await;
    let other_app = an_app_token(&fx, &other).await;

    let own = list_notifications(&fx, &own_app, None)
        .await
        .expect("an app lists its organisation's notifications");
    assert!(
        own.iter().any(|n| n.organisation == owner.organisation),
        "the release's notification is visible to its own organisation"
    );
    assert!(own.iter().all(|n| n.organisation == owner.organisation));

    let theirs = list_notifications(&fx, &other_app, None)
        .await
        .expect("another org's app lists its own, empty, notifications");
    assert!(
        theirs.iter().all(|n| n.organisation == other.organisation),
        "{theirs:?}"
    );

    let err = list_notifications(&fx, &other_app, Some(owner.organisation.clone()))
        .await
        .expect_err("naming another organisation is refused");
    assert_eq!(err.code(), tonic::Code::PermissionDenied, "{err:?}");

    let err = fx
        .notifications()
        .listen_notifications(authed(
            &other_app,
            ListenNotificationsRequest {
                organisation: Some(owner.organisation.clone()),
                project: None,
            },
        ))
        .await
        .expect_err("listening to another organisation is refused");
    assert_eq!(err.code(), tonic::Code::PermissionDenied, "{err:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_service_account_creates_a_durable_subscription_for_any_organisation() {
    use crate::accepttest::fixtures::{RESTRICTED_FIXTURE_SERVICE_ACCOUNT_KEY, restricted_fixture};

    let fx = restricted_fixture().await.expect("fixture");
    let organisation = format!("service-org-{}", uuid::Uuid::now_v7());
    sqlx::query("INSERT INTO organisations (id, name) VALUES ($1, $2)")
        .bind(uuid::Uuid::now_v7())
        .bind(&organisation)
        .execute(&fx.db)
        .await
        .expect("organisation");

    let created = EventSubscriptionServiceClient::new(fx.channel.clone())
        .create_event_subscription(authed(
            RESTRICTED_FIXTURE_SERVICE_ACCOUNT_KEY,
            CreateEventSubscriptionRequest {
                organisation: organisation.clone(),
                name: "forage-integrations".into(),
                resource_types: vec!["integration_event".into()],
                ..Default::default()
            },
        ))
        .await
        .expect("a service account owns no app or user row, and must still create one")
        .into_inner()
        .subscription
        .expect("subscription");

    assert_eq!(created.organisation, organisation);
    assert_eq!(created.resource_types, vec!["integration_event"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn forest_reserved_subscription_names_are_refused_to_members() {
    let fx = crate::accepttest::fixtures::fixture().await.unwrap();
    let owner = a_member_of_a_new_organisation(&fx).await;

    let err = EventSubscriptionServiceClient::new(fx.channel.clone())
        .create_event_subscription(authed(
            &owner.token,
            CreateEventSubscriptionRequest {
                organisation: owner.organisation.clone(),
                name: "forage-integrations".into(),
                resource_types: vec!["integration_event".into()],
                ..Default::default()
            },
        ))
        .await
        .expect_err("a member must not claim Forage's subscription name");
    assert_eq!(err.code(), tonic::Code::PermissionDenied, "{err:?}");

    let err = EventServiceClient::new(fx.channel.clone())
        .acknowledge_events(authed(
            &owner.token,
            AcknowledgeEventsRequest {
                organisation: owner.organisation.clone(),
                subscription_name: "forage-integrations".into(),
                sequence: 1,
            },
        ))
        .await
        .expect_err("a member must not move Forage's cursor");
    assert_eq!(err.code(), tonic::Code::PermissionDenied, "{err:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_subscription_from_latest_skips_the_organisations_history() {
    use crate::accepttest::fixtures::{RESTRICTED_FIXTURE_SERVICE_ACCOUNT_KEY, restricted_fixture};

    let fx = restricted_fixture().await.expect("fixture");
    let organisation = format!("service-org-{}", uuid::Uuid::now_v7());
    sqlx::query("INSERT INTO organisations (id, name) VALUES ($1, $2)")
        .bind(uuid::Uuid::now_v7())
        .bind(&organisation)
        .execute(&fx.db)
        .await
        .expect("organisation");
    let newest: i64 = sqlx::query_scalar(
        "INSERT INTO org_events (organisation, resource_type, action, resource_id)
         VALUES ($1, 'approval', 'requested', 'old') RETURNING sequence",
    )
    .bind(&organisation)
    .fetch_one(&fx.db)
    .await
    .expect("an earlier event");

    let client = EventSubscriptionServiceClient::new(fx.channel.clone());
    let create = |name: &str, from_latest: bool| {
        let req = CreateEventSubscriptionRequest {
            organisation: organisation.clone(),
            name: name.into(),
            resource_types: vec!["approval".into()],
            from_latest,
            ..Default::default()
        };
        let mut client = client.clone();
        async move {
            client
                .create_event_subscription(authed(RESTRICTED_FIXTURE_SERVICE_ACCOUNT_KEY, req))
                .await
                .expect("create subscription")
                .into_inner()
                .subscription
                .expect("subscription")
                .cursor
        }
    };

    assert_eq!(create("forage-approvals", true).await, newest);
    assert_eq!(create("forage-everything", false).await, 0);

    let quiet = format!("service-org-{}", uuid::Uuid::now_v7());
    sqlx::query("INSERT INTO organisations (id, name) VALUES ($1, $2)")
        .bind(uuid::Uuid::now_v7())
        .bind(&quiet)
        .execute(&fx.db)
        .await
        .expect("organisation");
    let cursor = client
        .clone()
        .create_event_subscription(authed(
            RESTRICTED_FIXTURE_SERVICE_ACCOUNT_KEY,
            CreateEventSubscriptionRequest {
                organisation: quiet,
                name: "forage-approvals".into(),
                from_latest: true,
                ..Default::default()
            },
        ))
        .await
        .expect("create subscription")
        .into_inner()
        .subscription
        .expect("subscription")
        .cursor;
    assert_eq!(cursor, 0, "an organisation with no events starts at 0");
}
