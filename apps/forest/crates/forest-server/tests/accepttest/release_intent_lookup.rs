use connectrpc::{
    ErrorCode, Protocol,
    client::{ClientConfig, HttpClient},
};
use forest_grpc_interface::{CreateOrganisationRequest, RegisterRequest};
use forest_release_intents_proto::forest::v1::{
    GetReleaseIntentRequest, ListReleaseIntentsRequest, ReleaseIntentServiceClient,
    WatchReleaseIntentRequest, get_release_intent_request::Identifier,
    list_release_intents_request::Filter,
};
use uuid::Uuid;

use super::fixtures::{Fixture, fixture};
use super::oauth_client_token_scope::{client_token, machine_app_with_scopes};

async fn account(fixture: &Fixture) -> anyhow::Result<(String, String)> {
    let id = Uuid::now_v7();
    let token = fixture
        .users()
        .register(RegisterRequest {
            username: format!("lookup-{id}"),
            email: format!("lookup-{id}@test.com"),
            password: "TestPassword123!".into(),
        })
        .await?
        .into_inner()
        .tokens
        .unwrap()
        .access_token;
    let org = format!("lookup-{id}");
    let mut request = tonic::Request::new(CreateOrganisationRequest { name: org.clone() });
    request
        .metadata_mut()
        .insert("authorization", format!("Bearer {token}").parse()?);
    fixture.organisations().create_organisation(request).await?;
    Ok((org, token))
}

fn client(fixture: &Fixture, token: &str) -> ReleaseIntentServiceClient<HttpClient> {
    ReleaseIntentServiceClient::new(
        HttpClient::plaintext_http2_only(),
        ClientConfig::new(format!("http://{}", fixture.rpc_addr).parse().unwrap())
            .with_protocol(Protocol::Grpc)
            .with_default_header("authorization", format!("Bearer {token}")),
    )
}

async fn seed(fixture: &Fixture, org: &str, slug: &str) -> anyhow::Result<(Uuid, Uuid, Vec<Uuid>)> {
    let project: Uuid = sqlx::query_scalar(
        "INSERT INTO projects (organisation, project) VALUES ($1, 'p') RETURNING id",
    )
    .bind(org)
    .fetch_one(&fixture.db)
    .await?;
    let artifact = Uuid::new_v4();
    let annotation: Uuid = sqlx::query_scalar(
        "INSERT INTO annotations (slug, artifact_id, metadata, source, context, project_id, ref)
         VALUES ($1, $2, '{}', '{}', jsonb_build_object('title', 'test'), $3,
                 jsonb_build_object('commit_sha', 'test')) RETURNING id",
    )
    .bind(slug)
    .bind(artifact)
    .bind(project)
    .fetch_one(&fixture.db)
    .await?;
    let first = Uuid::new_v4().as_u128() & !0xffff;
    let ids = (0..60)
        .map(|offset| Uuid::from_u128(first + offset))
        .collect::<Vec<_>>();
    sqlx::query(
        "INSERT INTO release_intents (id, project_id, artifact, annotation_id, created, status)
         SELECT id, $2, $3, $4, TIMESTAMPTZ '2026-01-01 00:00:00+00', 'SUCCEEDED'
         FROM unnest($1::uuid[]) AS u(id)",
    )
    .bind(&ids)
    .bind(project)
    .bind(artifact)
    .bind(annotation)
    .execute(&fixture.db)
    .await?;
    Ok((annotation, artifact, ids))
}

#[tokio::test(flavor = "multi_thread")]
async fn release_intent_lookup_finds_an_old_uuid_but_never_guesses_an_ambiguous_prefix()
-> anyhow::Result<()> {
    let fixture = fixture().await?;
    let (org, token) = account(&fixture).await?;
    let slug = format!("test-{}", Uuid::new_v4());
    let (annotation, artifact, ids) = seed(&fixture, &org, &slug).await?;
    sqlx::query("UPDATE release_intents SET created = created - interval '1 day' WHERE id = $1")
        .bind(ids[0])
        .execute(&fixture.db)
        .await?;
    let client = client(&fixture, &token);
    let exact = GetReleaseIntentRequest {
        organisation: org.clone(),
        identifier: Some(Identifier::Id(ids[0].to_string())),
        ..Default::default()
    };
    let found = client.get_release_intent(exact.clone()).await?.into_owned();
    let intent = found.intent.as_option().unwrap();
    assert_eq!(intent.id, ids[0].to_string());
    assert_eq!(intent.annotation_id, annotation.to_string());
    assert_eq!(intent.artifact_id, artifact.to_string());
    assert_eq!(intent.slug.as_deref(), Some(slug.as_str()));
    assert_eq!(found.annotation.context.title, "test");

    let json_client = ReleaseIntentServiceClient::new(
        HttpClient::plaintext_http2_only(),
        ClientConfig::new(format!("http://{}", fixture.rpc_addr).parse()?)
            .json()
            .with_default_header("authorization", format!("Bearer {token}")),
    );
    assert_eq!(
        json_client
            .get_release_intent(exact)
            .await?
            .into_owned()
            .intent
            .id,
        ids[0].to_string()
    );

    let prefix = ids[0].simple().to_string()[..8].to_ascii_uppercase();
    let ambiguous = client
        .get_release_intent(GetReleaseIntentRequest {
            organisation: org.clone(),
            identifier: Some(Identifier::IdPrefix(prefix)),
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert_eq!(ambiguous.code, ErrorCode::FailedPrecondition);

    let absent = client
        .get_release_intent(GetReleaseIntentRequest {
            organisation: org,
            identifier: Some(Identifier::Id(Uuid::new_v4().to_string())),
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert_eq!(absent.code, ErrorCode::NotFound);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn release_intent_lookup_pages_every_attempt_at_equal_timestamps_without_cross_tenant_reads()
-> anyhow::Result<()> {
    let fixture = fixture().await?;
    let (org, token) = account(&fixture).await?;
    let (other, other_token) = account(&fixture).await?;
    let slug = format!("test-{}", Uuid::new_v4());
    let (_, artifact, ids) = seed(&fixture, &org, &slug).await?;
    let outsider = client(&fixture, &other_token);
    let owner = client(&fixture, &token);
    let request = ListReleaseIntentsRequest {
        filter: Some(Filter::Slug(slug)),
        page_size: 17,
        ..Default::default()
    };
    let denied = outsider
        .list_release_intents(request.clone())
        .await
        .unwrap_err();
    assert_eq!(denied.code, ErrorCode::NotFound);
    let denied = outsider
        .get_release_intent(GetReleaseIntentRequest {
            organisation: other,
            identifier: Some(Identifier::Id(ids[0].to_string())),
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert_eq!(denied.code, ErrorCode::NotFound);

    let mut page_token = String::new();
    let mut seen = Vec::new();
    for _ in 0..4 {
        let response = owner
            .list_release_intents(ListReleaseIntentsRequest {
                page_token,
                ..request.clone()
            })
            .await?
            .into_owned();
        for intent in response.intents {
            assert_eq!(intent.artifact_id, artifact.to_string());
            seen.push(intent.id.parse::<Uuid>()?);
        }
        page_token = response.next_page_token;
        if seen.len() == 17 {
            let changed_filter = owner
                .list_release_intents(ListReleaseIntentsRequest {
                    organisation: Some(org.clone()),
                    project: Some("p".into()),
                    filter: Some(Filter::ArtifactId(Uuid::new_v4().to_string())),
                    page_token: page_token.clone(),
                    ..Default::default()
                })
                .await
                .unwrap_err();
            assert_eq!(changed_filter.code, ErrorCode::InvalidArgument);
        }
    }
    assert!(page_token.is_empty());
    assert_eq!(seen, ids.into_iter().rev().collect::<Vec<_>>());
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn release_intent_lookup_requires_the_release_read_grant_and_its_tenant() -> anyhow::Result<()>
{
    let fixture = fixture().await?;
    let (org, owner_token) = account(&fixture).await?;
    let (foreign, _) = account(&fixture).await?;
    let org_id: Uuid = sqlx::query_scalar("SELECT id FROM organisations WHERE name = $1")
        .bind(&org)
        .fetch_one(&fixture.db)
        .await?;
    let (client_id, client_secret) = machine_app_with_scopes(
        &fixture,
        &owner_token,
        &org_id.to_string(),
        &["releases:read", "components:publish"],
    )
    .await;
    let reader = client_token(&client_id, &client_secret, &["releases:read"]).await;
    let publisher = client_token(&client_id, &client_secret, &["components:publish"]).await;
    let slug = format!("test-{}", Uuid::new_v4());
    let (_, _, ids) = seed(&fixture, &org, &slug).await?;
    let foreign_slug = format!("test-{}", Uuid::new_v4());
    let (_, _, foreign_ids) = seed(&fixture, &foreign, &foreign_slug).await?;
    let request = GetReleaseIntentRequest {
        organisation: org.clone(),
        identifier: Some(Identifier::Id(ids[0].to_string())),
        ..Default::default()
    };
    let list = ListReleaseIntentsRequest {
        filter: Some(Filter::Slug(slug)),
        page_size: 1,
        ..Default::default()
    };
    let read = client(&fixture, &reader);
    assert_eq!(
        read.get_release_intent(request.clone())
            .await?
            .into_owned()
            .intent
            .id,
        ids[0].to_string()
    );
    assert_eq!(
        read.list_release_intents(list.clone())
            .await?
            .into_owned()
            .intents[0]
            .id,
        ids[59].to_string()
    );
    let publish = client(&fixture, &publisher);
    let watch = WatchReleaseIntentRequest {
        organisation: org.clone(),
        id: ids[0].to_string(),
        ..Default::default()
    };
    assert_eq!(
        read.watch_release_intent(watch.clone())
            .await
            .unwrap_err()
            .code,
        ErrorCode::Unavailable
    );
    assert_eq!(
        publish
            .watch_release_intent(watch.clone())
            .await
            .unwrap_err()
            .code,
        ErrorCode::PermissionDenied
    );
    assert_eq!(
        read.watch_release_intent(WatchReleaseIntentRequest {
            projection_receipt: Some("not-a-receipt".into()),
            ..watch.clone()
        })
        .await
        .unwrap_err()
        .code,
        ErrorCode::InvalidArgument
    );
    assert_eq!(
        read.watch_release_intent(WatchReleaseIntentRequest {
            organisation: foreign.clone(),
            id: foreign_ids[0].to_string(),
            ..watch
        })
        .await
        .unwrap_err()
        .code,
        ErrorCode::NotFound
    );
    assert_eq!(
        publish.get_release_intent(request).await.unwrap_err().code,
        ErrorCode::PermissionDenied
    );
    assert_eq!(
        publish.list_release_intents(list).await.unwrap_err().code,
        ErrorCode::PermissionDenied
    );
    assert_eq!(
        read.get_release_intent(GetReleaseIntentRequest {
            organisation: foreign,
            identifier: Some(Identifier::Id(foreign_ids[0].to_string())),
            ..Default::default()
        })
        .await
        .unwrap_err()
        .code,
        ErrorCode::NotFound
    );
    assert_eq!(
        read.list_release_intents(ListReleaseIntentsRequest {
            filter: Some(Filter::Slug(foreign_slug)),
            ..Default::default()
        })
        .await
        .unwrap_err()
        .code,
        ErrorCode::NotFound
    );
    Ok(())
}
