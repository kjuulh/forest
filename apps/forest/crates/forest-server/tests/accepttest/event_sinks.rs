use forest_grpc_interface::event_sink_service_client::EventSinkServiceClient;
use forest_grpc_interface::secret_service_client::SecretServiceClient;
use forest_grpc_interface::*;
use tonic::metadata::MetadataValue;

use crate::accepttest::fixtures::{
    Fixture, RESTRICTED_FIXTURE_SERVICE_ACCOUNT_KEY, fixture, restricted_fixture,
};

const SECRET_VALUE: &str = "sink_0123456789abcdefSECRET";
const MAPPING: &str = "#{ event_name: \"dash0.deployment\", body: event.project }";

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
            username: format!("sinks-{}", uuid::Uuid::now_v7()),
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
    let name = format!("sinks-org-{}", uuid::Uuid::now_v7());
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
    let org = Org {
        fx,
        name,
        admin,
        member,
        outsider,
    };
    SecretServiceClient::new(org.fx.channel.clone())
        .set_secret(authed(
            &org.admin,
            SetSecretRequest {
                organisation: org.name.clone(),
                name: "dash0-ingest".into(),
                value: SECRET_VALUE.into(),
                ..Default::default()
            },
        ))
        .await
        .expect("set secret");
    org
}

fn definition() -> EventSinkDefinition {
    EventSinkDefinition {
        sink: "dash0".into(),
        credential: "dash0-ingest".into(),
        filters: Some(EventSinkFilters {
            projects: vec![],
            environments: vec![],
            event_types: vec!["deployment.*".into()],
        }),
        mapping: MAPPING.into(),
        enabled: true,
    }
}

impl Org {
    fn client(&self) -> EventSinkServiceClient<tonic::transport::Channel> {
        EventSinkServiceClient::new(self.fx.channel.clone())
    }

    async fn create(
        &self,
        token: &str,
        name: &str,
        definition: EventSinkDefinition,
    ) -> tonic::Result<EventSink> {
        self.client()
            .create_event_sink(authed(
                token,
                CreateEventSinkRequest {
                    organisation: self.name.clone(),
                    name: name.into(),
                    definition: Some(definition),
                },
            ))
            .await
            .map(|r| r.into_inner().event_sink.unwrap())
    }

    async fn update(&self, token: &str, req: UpdateEventSinkRequest) -> tonic::Result<EventSink> {
        self.client()
            .update_event_sink(authed(
                token,
                UpdateEventSinkRequest {
                    organisation: self.name.clone(),
                    ..req
                },
            ))
            .await
            .map(|r| r.into_inner().event_sink.unwrap())
    }

    async fn get(&self, token: &str, name: &str) -> tonic::Result<EventSink> {
        self.client()
            .get_event_sink(authed(
                token,
                GetEventSinkRequest {
                    organisation: self.name.clone(),
                    lookup: Some(get_event_sink_request::Lookup::Name(name.into())),
                },
            ))
            .await
            .map(|r| r.into_inner().event_sink.unwrap())
    }

    async fn list(&self, token: &str) -> tonic::Result<Vec<EventSink>> {
        self.client()
            .list_event_sinks(authed(
                token,
                ListEventSinksRequest {
                    organisation: self.name.clone(),
                    matching: None,
                },
            ))
            .await
            .map(|r| r.into_inner().event_sinks)
    }

    async fn delete(&self, token: &str, name: &str) -> tonic::Result<()> {
        self.client()
            .delete_event_sink(authed(
                token,
                DeleteEventSinkRequest {
                    organisation: self.name.clone(),
                    name: name.into(),
                },
            ))
            .await
            .map(|_| ())
    }
}

async fn import_as(
    token: &str,
    org: &str,
    name: &str,
    id: &str,
) -> tonic::Result<ImportEventSinkResponse> {
    let fx = restricted_fixture().await.unwrap();
    EventSinkServiceClient::new(fx.channel.clone())
        .import_event_sink(authed(
            token,
            ImportEventSinkRequest {
                organisation: org.into(),
                name: name.into(),
                id: id.into(),
                definition: Some(definition()),
                created_by: "legacy-user".into(),
            },
        ))
        .await
        .map(|r| r.into_inner())
}

#[tokio::test(flavor = "multi_thread")]
async fn an_admin_creates_a_sink_that_members_can_read() {
    let org = an_org().await;

    let created = org.create(&org.admin, "dash0", definition()).await.unwrap();

    assert_eq!(created.sink, "dash0");
    assert_eq!(created.credential, "dash0-ingest");
    assert!(created.enabled);
    assert!(uuid::Uuid::parse_str(&created.id).is_ok());
    let read = org.get(&org.member, "dash0").await.unwrap();
    assert_eq!(read, created);
    assert_eq!(org.list(&org.member).await.unwrap(), vec![created]);
}

#[tokio::test(flavor = "multi_thread")]
async fn members_cannot_create_change_or_delete_sinks() {
    let org = an_org().await;
    org.create(&org.admin, "dash0", definition()).await.unwrap();

    let create = org.create(&org.member, "other", definition()).await;
    let update = org
        .update(
            &org.member,
            UpdateEventSinkRequest {
                name: "dash0".into(),
                enabled: Some(false),
                ..Default::default()
            },
        )
        .await;
    let delete = org.delete(&org.member, "dash0").await;

    assert_eq!(create.unwrap_err().code(), tonic::Code::PermissionDenied);
    assert_eq!(update.unwrap_err().code(), tonic::Code::PermissionDenied);
    assert_eq!(delete.unwrap_err().code(), tonic::Code::PermissionDenied);
    assert!(org.get(&org.admin, "dash0").await.unwrap().enabled);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_outsider_cannot_see_or_create_another_organisations_sinks() {
    let org = an_org().await;
    org.create(&org.admin, "dash0", definition()).await.unwrap();

    assert_eq!(
        org.list(&org.outsider).await.unwrap_err().code(),
        tonic::Code::PermissionDenied
    );
    assert_eq!(
        org.get(&org.outsider, "dash0").await.unwrap_err().code(),
        tonic::Code::PermissionDenied
    );
    assert_eq!(
        org.create(&org.outsider, "x", definition())
            .await
            .unwrap_err()
            .code(),
        tonic::Code::PermissionDenied
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_credential_must_be_an_existing_secret_and_the_mapping_must_compile() {
    let org = an_org().await;

    let missing = org
        .create(
            &org.admin,
            "a",
            EventSinkDefinition {
                credential: "no-such-secret".into(),
                ..definition()
            },
        )
        .await
        .unwrap_err();
    let broken = org
        .create(
            &org.admin,
            "b",
            EventSinkDefinition {
                mapping: "#{ body: ".into(),
                ..definition()
            },
        )
        .await
        .unwrap_err();
    let wildcard = org
        .create(
            &org.admin,
            "c",
            EventSinkDefinition {
                filters: Some(EventSinkFilters {
                    event_types: vec!["*".into()],
                    ..Default::default()
                }),
                ..definition()
            },
        )
        .await
        .unwrap_err();

    assert_eq!(missing.code(), tonic::Code::InvalidArgument);
    assert!(missing.message().contains("no-such-secret"), "{missing:?}");
    assert_eq!(broken.code(), tonic::Code::InvalidArgument);
    assert!(broken.message().contains("mapping"), "{broken:?}");
    assert_eq!(wildcard.code(), tonic::Code::InvalidArgument);
    assert!(org.list(&org.admin).await.unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn creating_the_same_sink_twice_is_idempotent_but_a_different_one_is_refused() {
    let org = an_org().await;
    let first = org.create(&org.admin, "dash0", definition()).await.unwrap();

    let again = org.create(&org.admin, "dash0", definition()).await.unwrap();
    let different = org
        .create(
            &org.admin,
            "dash0",
            EventSinkDefinition {
                enabled: false,
                ..definition()
            },
        )
        .await
        .unwrap_err();

    assert_eq!(again, first);
    assert_eq!(different.code(), tonic::Code::AlreadyExists);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_update_changes_only_the_given_fields_and_a_stale_revision_is_refused() {
    let org = an_org().await;
    let created = org.create(&org.admin, "dash0", definition()).await.unwrap();

    let updated = org
        .update(
            &org.admin,
            UpdateEventSinkRequest {
                name: "dash0".into(),
                filters: Some(EventSinkFilters {
                    environments: vec!["prod".into()],
                    event_types: vec!["deployment.failed".into()],
                    ..Default::default()
                }),
                credential: Some(String::new()),
                expected_revision: Some(created.revision),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let unchanged = org
        .update(
            &org.admin,
            UpdateEventSinkRequest {
                name: "dash0".into(),
                enabled: Some(true),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let stale = org
        .update(
            &org.admin,
            UpdateEventSinkRequest {
                name: "dash0".into(),
                enabled: Some(false),
                expected_revision: Some(created.revision),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();

    assert_eq!(updated.id, created.id);
    assert_eq!(updated.credential, "");
    assert_eq!(updated.mapping, MAPPING);
    assert_eq!(updated.filters.unwrap().environments, vec!["prod"]);
    assert_eq!(updated.revision, created.revision + 1);
    assert_eq!(unchanged.revision, updated.revision);
    assert_eq!(stale.code(), tonic::Code::Aborted);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_deleted_sink_is_gone_and_a_new_one_with_its_name_gets_a_new_id() {
    let org = an_org().await;
    let first = org.create(&org.admin, "dash0", definition()).await.unwrap();

    org.delete(&org.admin, "dash0").await.unwrap();

    assert_eq!(
        org.get(&org.admin, "dash0").await.unwrap_err().code(),
        tonic::Code::NotFound
    );
    assert_eq!(
        org.delete(&org.admin, "dash0").await.unwrap_err().code(),
        tonic::Code::NotFound
    );
    let second = org.create(&org.admin, "dash0", definition()).await.unwrap();
    assert_ne!(second.id, first.id);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_sink_can_be_read_by_id() {
    let org = an_org().await;
    let created = org.create(&org.admin, "dash0", definition()).await.unwrap();

    let by_id = org
        .client()
        .get_event_sink(authed(
            &org.member,
            GetEventSinkRequest {
                organisation: org.name.clone(),
                lookup: Some(get_event_sink_request::Lookup::Id(created.id.clone())),
            },
        ))
        .await
        .unwrap()
        .into_inner()
        .event_sink
        .unwrap();

    assert_eq!(by_id, created);
}

#[tokio::test(flavor = "multi_thread")]
async fn listing_with_an_event_returns_only_enabled_sinks_whose_filters_match() {
    let org = an_org().await;
    org.create(&org.admin, "deploys", definition())
        .await
        .unwrap();
    org.create(
        &org.admin,
        "prod-only",
        EventSinkDefinition {
            filters: Some(EventSinkFilters {
                environments: vec!["prod".into()],
                ..Default::default()
            }),
            ..definition()
        },
    )
    .await
    .unwrap();
    org.create(
        &org.admin,
        "paused",
        EventSinkDefinition {
            enabled: false,
            ..definition()
        },
    )
    .await
    .unwrap();

    let matching = org
        .client()
        .list_event_sinks(authed(
            &org.member,
            ListEventSinksRequest {
                organisation: org.name.clone(),
                matching: Some(EventSinkMatch {
                    project: "api".into(),
                    environment: "dev".into(),
                    event_type: "deployment.succeeded".into(),
                }),
            },
        ))
        .await
        .unwrap()
        .into_inner()
        .event_sinks;

    let names: Vec<&str> = matching.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, ["deploys"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn only_a_service_account_lists_every_organisations_sinks() {
    let org = an_org().await;
    org.create(&org.admin, "dash0", definition()).await.unwrap();

    let as_user = org
        .client()
        .list_event_sinks(authed(&org.admin, ListEventSinksRequest::default()))
        .await
        .unwrap_err();
    let fx = restricted_fixture().await.unwrap();
    let all = EventSinkServiceClient::new(fx.channel.clone())
        .list_event_sinks(authed(
            RESTRICTED_FIXTURE_SERVICE_ACCOUNT_KEY,
            ListEventSinksRequest::default(),
        ))
        .await
        .unwrap()
        .into_inner()
        .event_sinks;

    assert_eq!(as_user.code(), tonic::Code::PermissionDenied);
    assert!(all.iter().any(|s| s.organisation == org.name));
}

#[tokio::test(flavor = "multi_thread")]
async fn an_import_keeps_the_id_and_runs_once_even_after_a_delete() {
    let org = an_org().await;
    let id = uuid::Uuid::new_v4().to_string();

    let first = import_as(
        RESTRICTED_FIXTURE_SERVICE_ACCOUNT_KEY,
        &org.name,
        "dash0",
        &id,
    )
    .await
    .unwrap();
    let again = import_as(
        RESTRICTED_FIXTURE_SERVICE_ACCOUNT_KEY,
        &org.name,
        "dash0",
        &id,
    )
    .await
    .unwrap();
    org.delete(&org.admin, "dash0").await.unwrap();
    let after_delete = import_as(
        RESTRICTED_FIXTURE_SERVICE_ACCOUNT_KEY,
        &org.name,
        "dash0",
        &id,
    )
    .await
    .unwrap();

    let imported = first.event_sink.unwrap();
    assert!(first.imported);
    assert_eq!(imported.id, id);
    assert_eq!(imported.created_by, "legacy-user");
    assert!(!again.imported);
    assert!(!after_delete.imported);
    assert!(after_delete.event_sink.is_none());
    assert_eq!(
        org.get(&org.admin, "dash0").await.unwrap_err().code(),
        tonic::Code::NotFound
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn only_a_service_account_may_import_and_an_id_cannot_move_between_sinks() {
    let org = an_org().await;
    let other = an_org().await;
    let id = uuid::Uuid::new_v4().to_string();

    let as_admin = org
        .client()
        .import_event_sink(authed(
            &org.admin,
            ImportEventSinkRequest {
                organisation: org.name.clone(),
                name: "dash0".into(),
                id: id.clone(),
                definition: Some(definition()),
                created_by: String::new(),
            },
        ))
        .await
        .unwrap_err();
    import_as(
        RESTRICTED_FIXTURE_SERVICE_ACCOUNT_KEY,
        &org.name,
        "dash0",
        &id,
    )
    .await
    .unwrap();
    let reused = import_as(
        RESTRICTED_FIXTURE_SERVICE_ACCOUNT_KEY,
        &other.name,
        "dash0",
        &id,
    )
    .await
    .unwrap_err();

    assert_eq!(as_admin.code(), tonic::Code::PermissionDenied);
    assert_eq!(reused.code(), tonic::Code::AlreadyExists);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_secret_lists_the_sinks_that_send_it() {
    let org = an_org().await;
    org.create(&org.admin, "dash0", definition()).await.unwrap();

    let secret = SecretServiceClient::new(org.fx.channel.clone())
        .get_secret(authed(
            &org.member,
            GetSecretRequest {
                organisation: org.name.clone(),
                name: "dash0-ingest".into(),
            },
        ))
        .await
        .unwrap()
        .into_inner()
        .secret
        .unwrap();

    assert_eq!(
        secret.used_by,
        vec![SecretUsage {
            kind: "event_sink".into(),
            name: "dash0".into(),
            key: "credential".into(),
        }]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_event_log_holds_the_credential_name_never_its_value() {
    let org = an_org().await;
    org.create(&org.admin, "dash0", definition()).await.unwrap();

    let payloads: Vec<String> = sqlx::query_scalar(
        "SELECT data::text FROM es_events WHERE stream_id = $1 ORDER BY stream_version",
    )
    .bind(format!("forest-event-sink-{}/dash0", org.name))
    .fetch_all(&org.fx.db)
    .await
    .unwrap();

    assert_eq!(payloads.len(), 1);
    assert!(payloads[0].contains("dash0-ingest"));
    assert!(!payloads[0].contains(SECRET_VALUE));
}
