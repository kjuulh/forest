use forest_grpc_interface::GetReleaseIntentStatesRequest;

use crate::accepttest::fixtures::{Fixture, fixture};

fn authed_request<T>(token: &str, inner: T) -> tonic::Request<T> {
    let mut req = tonic::Request::new(inner);
    let val: tonic::metadata::MetadataValue<_> =
        format!("Bearer {token}").parse().expect("valid metadata");
    req.metadata_mut().insert("authorization", val);
    req
}

const SEEDED: usize = 60;
const ORG_CAP: usize = 50;

async fn register_user(fixture: &Fixture) -> String {
    let mut users = fixture.users();
    let username = format!("rih-{}", uuid::Uuid::now_v7());
    let email = format!("{}@test.com", uuid::Uuid::now_v7());
    let resp = users
        .register(forest_grpc_interface::RegisterRequest {
            username,
            email,
            password: "TestPassword123!".into(),
        })
        .await
        .expect("register user")
        .into_inner();
    resp.tokens.expect("tokens").access_token
}

async fn create_org(fixture: &Fixture, token: &str) -> String {
    let name = format!("org-{}", uuid::Uuid::now_v7());
    fixture
        .organisations()
        .create_organisation(authed_request(
            token,
            forest_grpc_interface::CreateOrganisationRequest { name: name.clone() },
        ))
        .await
        .expect("create organisation");
    name
}

async fn seed_intents(db: &sqlx::PgPool, org: &str) -> String {
    let project = format!("proj-{}", uuid::Uuid::now_v7());
    let project_id: uuid::Uuid = sqlx::query_scalar(
        "INSERT INTO projects (organisation, project) VALUES ($1, $2) RETURNING id",
    )
    .bind(org)
    .bind(&project)
    .fetch_one(db)
    .await
    .expect("insert project");

    for i in 0..SEEDED {
        sqlx::query(
            "INSERT INTO release_intents (artifact, annotation_id, project_id, status, created)
             VALUES ($1, $2, $3, 'COMPLETED', now() - make_interval(secs => $4::double precision))",
        )
        .bind(uuid::Uuid::now_v7())
        .bind(uuid::Uuid::now_v7())
        .bind(project_id)
        .bind((SEEDED - i) as f64)
        .execute(db)
        .await
        .expect("insert release intent");
    }

    project
}

#[tokio::test(flavor = "multi_thread")]
async fn project_scoped_intents_return_the_whole_history() {
    let fixture = fixture().await.unwrap();
    let token = register_user(&fixture).await;
    let org = create_org(&fixture, &token).await;
    let project = seed_intents(&fixture.db, &org).await;

    let resp = fixture
        .releases()
        .get_release_intent_states(authed_request(
            &token,
            GetReleaseIntentStatesRequest {
                organisation: org.clone(),
                project: Some(project),
                include_completed: true,
                exclude_previews: false,
            },
        ))
        .await
        .expect("get release intent states")
        .into_inner();

    assert_eq!(
        resp.release_intents.len(),
        SEEDED,
        "a project-scoped lookup must return every intent, not the {ORG_CAP} most recent — \
         anything it drops renders as an undeployed commit on the timeline",
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn org_wide_intents_stay_capped() {
    let fixture = fixture().await.unwrap();
    let token = register_user(&fixture).await;
    let org = create_org(&fixture, &token).await;
    seed_intents(&fixture.db, &org).await;

    let resp = fixture
        .releases()
        .get_release_intent_states(authed_request(
            &token,
            GetReleaseIntentStatesRequest {
                organisation: org,
                project: None,
                include_completed: true,
                exclude_previews: false,
            },
        ))
        .await
        .expect("get release intent states")
        .into_inner();

    assert_eq!(
        resp.release_intents.len(),
        ORG_CAP,
        "the org-wide feed spans every project and stays a recency window",
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn long_project_history_preserves_each_steps_retry_history() -> anyhow::Result<()> {
    let fixture = fixture().await?;
    let token = register_user(&fixture).await;
    let org = create_org(&fixture, &token).await;
    let project = seed_intents(&fixture.db, &org).await;
    let project_id: uuid::Uuid =
        sqlx::query_scalar("SELECT id FROM projects WHERE organisation = $1 AND project = $2")
            .bind(&org)
            .bind(&project)
            .fetch_one(&fixture.db)
            .await?;
    let environment_id: uuid::Uuid = sqlx::query_scalar(
        "INSERT INTO environments (organisation, name) VALUES ($1, 'prod') RETURNING id",
    )
    .bind(&org)
    .fetch_one(&fixture.db)
    .await?;
    let destination_id: uuid::Uuid = sqlx::query_scalar(
        "INSERT INTO destinations
             (name, environment, organisation, type_organisation, type_name,
              type_version, metadata, environment_id)
         VALUES ('prod', 'prod', $1, 'forest', 'noop', 1, '{}', $2) RETURNING id",
    )
    .bind(&org)
    .bind(environment_id)
    .fetch_one(&fixture.db)
    .await?;
    let mut previous = 0;
    for total in [8, 800] {
        let release_ids: Vec<uuid::Uuid> = sqlx::query_scalar(
            "WITH intents AS (
                 INSERT INTO release_intents (artifact, annotation_id, project_id, status)
                 SELECT gen_random_uuid(), gen_random_uuid(), $1, 'COMPLETED'
                 FROM generate_series(1, $3::int)
                 RETURNING id, artifact
             )
             INSERT INTO release_states
                 (release_intent_id, project_id, destination_id, artifact_id, status)
             SELECT id, $1, $2, artifact, 'SUCCEEDED' FROM intents
             RETURNING release_id",
        )
        .bind(project_id)
        .bind(destination_id)
        .bind(total - previous)
        .fetch_all(&fixture.db)
        .await?;
        previous = total;

        sqlx::query(
            "INSERT INTO release_events (release_id, event_type, payload)
             VALUES ($1, 'release.requeued', '{\"reason\":\"runner restarted\"}'),
                    ($2, 'release.requeued', '{\"reason\":\"lease expired\"}'),
                    ($1, 'release.succeeded', '{}'),
                    ($1, 'release.requeued', '{\"reason\":\"runner drained\"}')",
        )
        .bind(release_ids[0])
        .bind(release_ids[1])
        .execute(&fixture.db)
        .await?;

        let started = std::time::Instant::now();
        let response = fixture
            .releases()
            .get_release_intent_states(authed_request(
                &token,
                GetReleaseIntentStatesRequest {
                    organisation: org.clone(),
                    project: Some(project.clone()),
                    include_completed: true,
                    exclude_previews: false,
                },
            ))
            .await?
            .into_inner();
        eprintln!("{total} step-bearing intents: {:?}", started.elapsed());
        assert_eq!(response.release_intents.len(), SEEDED + total as usize);
        let step = |id: uuid::Uuid| {
            let id = id.to_string();
            response
                .release_intents
                .iter()
                .flat_map(|intent| &intent.steps)
                .find(|step| step.release_id == id)
                .expect("step survives the history lookup")
        };
        assert_eq!(
            step(release_ids[0]).interruptions,
            ["runner restarted", "runner drained"]
        );
        assert_eq!(step(release_ids[0]).attempt, Some(3));
        assert_eq!(step(release_ids[1]).interruptions, ["lease expired"]);
        assert_eq!(step(release_ids[1]).attempt, Some(2));
        assert!(step(release_ids[2]).interruptions.is_empty());
        assert_eq!(step(release_ids[2]).attempt, None);
    }
    Ok(())
}
