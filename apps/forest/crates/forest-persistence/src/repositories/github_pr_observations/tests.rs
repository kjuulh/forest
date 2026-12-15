use super::*;

async fn tenant(pool: &PgPool, name: &str) -> RepositoryScope {
    let organisation_id = Uuid::now_v7();
    sqlx::query("INSERT INTO organisations (id, name) VALUES ($1, $2)")
        .bind(organisation_id)
        .bind(name)
        .execute(pool)
        .await
        .unwrap();
    RepositoryScope {
        organisation_id,
        installation_id: NonZeroU64::MIN,
        repository_id: NonZeroU64::new(47).unwrap(),
    }
}

fn pull() -> Hint {
    Hint::PullRequest {
        number: NonZeroU64::new(59).unwrap(),
    }
}

#[sqlx::test(migrations = "../forest-server/migrations")]
async fn concurrent_delivery_retries_emit_once_without_crossing_tenants(pool: PgPool) {
    let first = tenant(&pool, "first").await;
    let second = tenant(&pool, "second").await;
    let delivery = Uuid::now_v7();
    let (a, b) = tokio::join!(
        record(&pool, &first, delivery, pull()),
        record(&pool, &first, delivery, pull())
    );
    assert!(matches!(
        (a.unwrap(), b.unwrap()),
        (Recorded::New { .. }, Recorded::Duplicate) | (Recorded::Duplicate, Recorded::New { .. })
    ));
    assert!(matches!(
        record(&pool, &second, delivery, Hint::BranchMoved)
            .await
            .unwrap(),
        Recorded::New { .. }
    ));
    let events: Vec<(String, String, String, serde_json::Value)> = sqlx::query_as(
        "SELECT organisation, action, resource_id, metadata FROM org_events WHERE resource_type=$1 ORDER BY organisation",
    ).bind(RESOURCE_TYPE).fetch_all(&pool).await.unwrap();
    let ids = json!({"installation_id":"1","repository_id":"47"});
    assert_eq!(
        events,
        vec![
            (
                "first".into(),
                "pull_request".into(),
                "59".into(),
                ids.clone()
            ),
            ("second".into(), "branch_moved".into(), "".into(), ids)
        ]
    );
}

#[sqlx::test(migrations = "../forest-server/migrations")]
async fn producer_can_retry_when_the_feed_write_rolls_back(pool: PgPool) {
    let scope = tenant(&pool, "test").await;
    let delivery = Uuid::now_v7();
    sqlx::query("ALTER TABLE org_events ADD CONSTRAINT test_reject_announcement CHECK (resource_type <> 'github_pr_observation')")
        .execute(&pool).await.unwrap();
    assert!(matches!(
        record(&pool, &scope, delivery, pull()).await,
        Err(RecordError::Database(_))
    ));
    sqlx::query("ALTER TABLE org_events DROP CONSTRAINT test_reject_announcement")
        .execute(&pool)
        .await
        .unwrap();
    assert!(matches!(
        record(&pool, &scope, delivery, pull()).await.unwrap(),
        Recorded::New { .. }
    ));
    assert_eq!(
        record(&pool, &scope, delivery, pull()).await.unwrap(),
        Recorded::Duplicate
    );
    let unknown = RepositoryScope {
        organisation_id: Uuid::now_v7(),
        ..scope
    };
    assert_eq!(
        record(&pool, &unknown, delivery, pull()).await.unwrap(),
        Recorded::UnknownOrganisation
    );
}
