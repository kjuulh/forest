use super::*;

const STATE_ID: &str = "hubspot.00000000-0000-0000-0000-000000000003";
const CONTENT: &str = "{\"version\":4,\"serial\":1}\n";
const DIGEST: [u8; 32] = [
    0x48, 0x96, 0x62, 0x7f, 0x1d, 0x5d, 0xb3, 0xea, 0xfa, 0x26, 0x07, 0xe9, 0x30, 0x45, 0xe2, 0xe4,
    0xc5, 0x2a, 0x15, 0x12, 0x92, 0x2c, 0xf1, 0xd3, 0xdc, 0xd0, 0x44, 0x98, 0x13, 0x1b, 0x48, 0x1a,
];

async fn fixture(pool: &PgPool) -> Pin {
    sqlx::raw_sql(
        "INSERT INTO organisations (id, name) VALUES
            ('00000000-0000-0000-0000-000000000001', 'fixture'),
            ('00000000-0000-0000-0000-000000000002', 'other');
         INSERT INTO projects (id, organisation, project) VALUES
            ('00000000-0000-0000-0000-000000000003', 'fixture', 'infra'),
            ('00000000-0000-0000-0000-000000000004', 'fixture', 'other');
         INSERT INTO environments (id, organisation, name) VALUES
            ('00000000-0000-0000-0000-000000000005', 'fixture', 'hubspot'),
            ('00000000-0000-0000-0000-000000000006', 'other', 'hubspot');
         INSERT INTO destinations
            (id, organisation, name, environment, environment_id, type_organisation, type_name, type_version, metadata)
         VALUES
            ('00000000-0000-0000-0000-000000000007', 'fixture', 'owns-state', 'hubspot',
             '00000000-0000-0000-0000-000000000005', 'forest', 'terraform', 1, '{}'),
            ('00000000-0000-0000-0000-000000000008', 'fixture', 'not-owner', 'hubspot',
             '00000000-0000-0000-0000-000000000005', 'forest', 'terraform', 1, '{}');",
    )
    .execute(pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO terraform_state_bindings (state_id, organisation, destination) VALUES ($1, 'fixture', 'owns-state')")
        .bind(STATE_ID)
        .execute(pool)
        .await
        .unwrap();
    let version = sqlx::query_scalar(
        "INSERT INTO terraform_states (state_id, content) VALUES ($1, $2) RETURNING id",
    )
    .bind(STATE_ID)
    .bind(CONTENT)
    .fetch_one(pool)
    .await
    .unwrap();
    Pin {
        organisation_id: Uuid::from_u128(1),
        project_id: Uuid::from_u128(3),
        environment_id: Uuid::from_u128(5),
        destination_id: Uuid::from_u128(7),
        version,
        sha256: DIGEST,
    }
}

async fn unavailable(pool: &PgPool, pin: &Pin) {
    assert!(read_snapshot(pool, pin).await.unwrap().is_none());
    assert!(!is_current(pool, pin).await.unwrap());
}

#[sqlx::test(migrations = "../forest-server/migrations")]
async fn only_the_registered_scope_with_the_existing_owner_can_read(pool: PgPool) {
    let pin = fixture(&pool).await;
    for wrong in [
        Pin {
            organisation_id: Uuid::from_u128(2),
            ..pin
        },
        Pin {
            project_id: Uuid::from_u128(4),
            ..pin
        },
        Pin {
            environment_id: Uuid::from_u128(6),
            ..pin
        },
        Pin {
            destination_id: Uuid::from_u128(8),
            ..pin
        },
        Pin { version: 0, ..pin },
        Pin {
            sha256: [0; 32],
            ..pin
        },
    ] {
        unavailable(&pool, &wrong).await;
    }
    sqlx::query("UPDATE terraform_state_bindings SET organisation = 'other'")
        .execute(&pool)
        .await
        .unwrap();
    unavailable(&pool, &pin).await;
    sqlx::query("DELETE FROM terraform_state_bindings")
        .execute(&pool)
        .await
        .unwrap();
    unavailable(&pool, &pin).await;
    let binding_count: i64 = sqlx::query_scalar("SELECT count(*) FROM terraform_state_bindings")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(binding_count, 0);
}

#[sqlx::test(migrations = "../forest-server/migrations")]
async fn reusing_the_old_destination_name_does_not_inherit_its_state(pool: PgPool) {
    let pin = fixture(&pool).await;
    assert!(is_current(&pool, &pin).await.unwrap());
    sqlx::query("DELETE FROM destinations WHERE id = $1")
        .bind(pin.destination_id)
        .execute(&pool)
        .await
        .unwrap();
    let replacement: Uuid = sqlx::query_scalar(
        "INSERT INTO destinations
           (organisation, name, environment, environment_id, type_organisation,
            type_name, type_version, metadata, created)
         SELECT organisation, destination, 'hubspot', $1, 'forest', 'terraform', 1,
                '{}', bound_at + INTERVAL '1 second'
         FROM terraform_state_bindings WHERE state_id = $2
         RETURNING id",
    )
    .bind(pin.environment_id)
    .bind(STATE_ID)
    .fetch_one(&pool)
    .await
    .unwrap();
    unavailable(&pool, &pin).await;
    unavailable(
        &pool,
        &Pin {
            destination_id: replacement,
            ..pin
        },
    )
    .await;
}

#[sqlx::test(migrations = "../forest-server/migrations")]
async fn a_preview_does_not_take_a_writer_lock_and_must_discard_a_moved_head(pool: PgPool) {
    let pin = fixture(&pool).await;
    let snapshot = read_snapshot(&pool, &pin).await.unwrap().unwrap();
    assert_eq!(snapshot.state_id(), STATE_ID);
    assert_eq!(snapshot.as_bytes(), CONTENT.as_bytes());
    assert!(is_current(&pool, &pin).await.unwrap());
    let locks: i64 = sqlx::query_scalar("SELECT count(*) FROM terraform_state_locks")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(locks, 0);
    // A real writer can take its lock and advance state while the copied snapshot is in use.
    sqlx::query("INSERT INTO terraform_state_locks (state_id, lock_id) VALUES ($1, 'writer')")
        .bind(STATE_ID)
        .execute(&pool)
        .await
        .unwrap();
    assert!(read_snapshot(&pool, &pin).await.unwrap().is_some());
    let other_version: i64 = sqlx::query_scalar(
        "INSERT INTO terraform_states (state_id, content) VALUES ($1, $2) RETURNING id",
    )
    .bind(STATE_ID)
    .bind(CONTENT)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(other_version > pin.version);
    // Even identical bytes at a newer version invalidate the preview. Neither
    // check may repair the head, clear the existing writer, or rebind state.
    unavailable(&pool, &pin).await;
    let head: Vec<(i64, String, String)> = sqlx::query_as(
        "SELECT s.id, l.lock_id, b.destination FROM terraform_states s
         JOIN terraform_state_locks l USING (state_id)
         JOIN terraform_state_bindings b USING (state_id)
         ORDER BY s.id",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        head,
        vec![
            (pin.version, "writer".into(), "owns-state".into()),
            (other_version, "writer".into(), "owns-state".into()),
        ]
    );
}

#[sqlx::test(migrations = "../forest-server/migrations")]
async fn a_protected_scope_or_locator_never_falls_back_to_plaintext(pool: PgPool) {
    let pin = fixture(&pool).await;
    let binding_id: Uuid = sqlx::query_scalar(
        "INSERT INTO terraform_protected_scopes
           (scope_id, organisation_id, environment_id, project_id, destination_id, class, writer_generation)
         VALUES (repeat('1', 64), $1, $2, $3, $4, 'prod', gen_random_uuid()) RETURNING binding_id",
    )
    .bind(pin.organisation_id)
    .bind(pin.environment_id)
    .bind(pin.project_id)
    .bind(pin.destination_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    // The target itself is protected even before any locator is attached.
    unavailable(&pool, &pin).await;
    sqlx::query("UPDATE terraform_protected_scopes SET destination_id = $1 WHERE binding_id = $2")
        .bind(Uuid::from_u128(8))
        .bind(binding_id)
        .execute(&pool)
        .await
        .unwrap();
    assert!(is_current(&pool, &pin).await.unwrap());
    // A protected alias associated with a different target also fences this locator.
    sqlx::query("INSERT INTO terraform_protected_locators (state_id, binding_id) VALUES ($1, $2)")
        .bind(STATE_ID)
        .bind(binding_id)
        .execute(&pool)
        .await
        .unwrap();
    unavailable(&pool, &pin).await;
}
