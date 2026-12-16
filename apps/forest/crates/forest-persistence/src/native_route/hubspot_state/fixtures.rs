use super::*;

pub async fn pilot_state(pool: &PgPool, org: &str, content: &str) -> Pin {
    let (organisation_id, project_id, destination_id, environment_id) = (
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
    );
    sqlx::query("INSERT INTO organisations (id, name) VALUES ($1, $2)")
        .bind(organisation_id)
        .bind(org)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO projects (id, organisation, project) VALUES ($1, $2, 'infrastructure-hubspot')")
        .bind(project_id).bind(org).execute(pool).await.unwrap();
    sqlx::query("INSERT INTO environments (id, organisation, name) VALUES ($1, $2, 'hubspot')")
        .bind(environment_id)
        .bind(org)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO destinations (id, organisation, name, environment, environment_id, type_organisation, type_name, type_version, metadata) VALUES ($1, $2, 'hubspot', 'hubspot', $3, 'forest', 'terraform', 1, '{}')")
        .bind(destination_id).bind(org).bind(environment_id).execute(pool).await.unwrap();
    sqlx::query("INSERT INTO terraform_state_bindings (state_id, organisation, destination) VALUES ($1, $2, 'hubspot')")
        .bind(format!("hubspot.{project_id}")).bind(org).execute(pool).await.unwrap();
    let version = advance_state(pool, project_id, content).await;
    let sha256: Vec<u8> = sqlx::query_scalar("SELECT sha256(convert_to($1, 'UTF8'))")
        .bind(content)
        .fetch_one(pool)
        .await
        .unwrap();
    Pin {
        organisation_id,
        project_id,
        destination_id,
        environment_id,
        version,
        sha256: sha256.try_into().unwrap(),
    }
}

pub async fn advance_state(pool: &PgPool, project: Uuid, content: &str) -> i64 {
    sqlx::query_scalar(
        "INSERT INTO terraform_states (state_id, content) VALUES ($1, $2) RETURNING id",
    )
    .bind(format!("hubspot.{project}"))
    .bind(content)
    .fetch_one(pool)
    .await
    .unwrap()
}

/// The fixture's original state is the only version and no release path was entered.
pub async fn assert_no_side_effects(pool: &PgPool, version: i64) {
    let state: Vec<i64> = sqlx::query_scalar("SELECT id FROM terraform_states")
        .fetch_all(pool)
        .await
        .unwrap();
    assert_eq!(state, [version]);
    let effects: (i64, i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM release_intents), (SELECT count(*) FROM terraform_state_locks),
                (SELECT count(*) FROM terraform_plans)",
    ).fetch_one(pool).await.unwrap();
    assert_eq!(effects, (0, 0, 0));
}
