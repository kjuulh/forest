use std::time::Duration;

use aws_sdk_s3::config::retry::RetryConfig;
use sqlx::{Postgres, Transaction};

use super::{fault_wire::LostAck, *};

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires local PostgreSQL and versioned S3"]
async fn lost_successful_put_and_publish_commit_recover_the_same_object_and_receipt(
    pool: PgPool,
) -> anyhow::Result<()> {
    let f = Fixture::new(pool).await?;
    f.lock().await?;
    let stage = f.stage(1).await?;
    let target: SocketAddr = std::env::var("FOREST_STATE_TEST_S3_ADDR")?.parse()?;
    let put_ack = LostAck::s3(target).await?;
    let client = Client::from_conf(
        f.client
            .config()
            .to_builder()
            .endpoint_url(format!("http://{}", put_ack.address))
            .retry_config(RetryConfig::disabled())
            .build(),
    );
    let blobs = StateBlobs::new(client, f.bucket.clone(), 8192);
    let blob = blobs.stage(&f.scope, stage.id, SEALED).await?;
    assert_eq!(
        put_ack.captured().as_deref(),
        Some(blob.version_id.as_str())
    );
    let key = f.key(stage.id);
    let versions = f
        .client
        .list_object_versions()
        .bucket(&f.bucket)
        .prefix(&key)
        .send()
        .await?;
    assert_eq!(
        versions
            .versions()
            .iter()
            .map(|v| v.version_id())
            .collect::<Vec<_>>(),
        [Some(blob.version_id.as_str())]
    );

    let fingerprint = stage.fingerprint();
    let (commit_ack, proxy_pool) = LostAck::postgres(&f.pool).await?;
    let result = StateGate::new(proxy_pool)
        .commit_write(&f.grant, stage, blob)
        .await;
    assert_eq!(commit_ack.captured().as_deref(), Some("COMMIT"));
    if let Err(error) = result {
        let receipt = f.gate.resolve_commit(&f.scope, &fingerprint).await;
        return Err(anyhow::anyhow!(
            "proxy recovery: {error}; direct receipt check: {receipt:?}"
        ));
    }
    assert!(f.reserve(1).await?.is_none());
    let counts = sqlx::query_as::<_, (i64, i64)>("SELECT
        (SELECT count(*) FROM terraform_protected_receipts WHERE scope_id = $1),
        (SELECT count(*) FROM forest_outbox WHERE stream = $2 AND event_type = 'state_version_published')")
        .bind(&f.scope).bind(f.stream("terraform_state_mutation")).fetch_one(&f.pool).await?;
    assert_eq!(counts, (1, 1));
    assert_eq!(f.versions().await?, 1);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires local PostgreSQL, versioned S3 and NATS"]
async fn lost_successful_read_authorization_commit_sends_no_body_and_never_decrypts(
    pool: PgPool,
) -> anyhow::Result<()> {
    let f = Fixture::new(pool).await?;
    let kms = Arc::new(FixtureKms::default());
    let state = native_state(&f.pool)
        .await?
        .with_protected_state(f.protected(None, kms.clone()), None);
    let path = format!("/{LOCATOR}");
    let lock = format!(r#"{{"ID":"{}"}}"#, f.lock_id);
    assert_eq!(
        call(
            &state,
            Method::POST,
            &format!("{path}/lock"),
            CREDENTIAL,
            &lock
        )
        .await
        .status(),
        StatusCode::OK
    );
    let body = format!(r#"{{"version":4,"lineage":"{}","serial":1}}"#, f.lineage);
    assert_eq!(
        call(
            &state,
            Method::POST,
            &format!("{path}?ID={}", f.lock_id),
            CREDENTIAL,
            &body
        )
        .await
        .status(),
        StatusCode::OK
    );
    assert_eq!(kms.calls.load(Ordering::Relaxed), 1);

    let (ack, proxy_pool) = LostAck::postgres(&f.pool).await?;
    let state = state.with_protected_state(
        f.protected_on(StateGate::new(proxy_pool), None, kms.clone()),
        None,
    );
    let response = call(&state, Method::GET, &path, CREDENTIAL, "").await;
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert!(to_bytes(response.into_body(), 4096).await?.is_empty());
    assert_eq!(kms.calls.load(Ordering::Relaxed), 1);
    assert_eq!(ack.captured().as_deref(), Some("COMMIT"));
    let committed: i64 = sqlx::query_scalar("SELECT count(*) FROM forest_outbox WHERE stream = $1 AND event_type = 'plaintext_release_authorized'")
        .bind(f.stream("terraform_state_audit")).fetch_one(&f.pool).await?;
    assert_eq!(committed, 1);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires local PostgreSQL and versioned S3"]
async fn restored_pending_attempt_cannot_collect_a_later_published_exact_version(
    pool: PgPool,
) -> anyhow::Result<()> {
    let f = Fixture::new(pool).await?;
    f.lock().await?;
    let stage = f.stage(1).await?;
    let record = stage.id;
    // Capture the SQL recovery cut after reservation, before publication. Leave S3 at its later point.
    let snapshot: (Option<Uuid>, i64, String) = sqlx::query_as(
        "SELECT s.head_id, s.epoch, a.status
        FROM terraform_protected_scopes s JOIN terraform_protected_attempts a USING (scope_id)
        WHERE s.scope_id = $1 AND a.id = $2",
    )
    .bind(&f.scope)
    .bind(record)
    .fetch_one(&f.pool)
    .await?;
    assert_eq!(snapshot, (None, 1, "pending".to_owned()));
    let published = f.write(stage).await?;
    let mut restored = f.pool.begin().await?;
    sqlx::query(
        "UPDATE terraform_protected_scopes SET head_id = $2, epoch = $3 WHERE scope_id = $1",
    )
    .bind(&f.scope)
    .bind(snapshot.0)
    .bind(snapshot.1)
    .execute(&mut *restored)
    .await?;
    sqlx::query("DELETE FROM terraform_protected_receipts WHERE scope_id = $1")
        .bind(&f.scope)
        .execute(&mut *restored)
        .await?;
    sqlx::query("DELETE FROM terraform_protected_versions WHERE scope_id = $1")
        .bind(&f.scope)
        .execute(&mut *restored)
        .await?;
    sqlx::query(
        "UPDATE terraform_protected_attempts SET status = $3 WHERE scope_id = $1 AND id = $2",
    )
    .bind(&f.scope)
    .bind(record)
    .bind(&snapshot.2)
    .execute(&mut *restored)
    .await?;
    restored.commit().await?;
    f.expire_attempt(record).await?;

    f.gate.hold_after_restore(&f.scope).await?;
    let gate: (String, i64, bool) = sqlx::query_as(
        "SELECT status, epoch, lock IS NULL FROM terraform_protected_scopes WHERE scope_id = $1",
    )
    .bind(&f.scope)
    .fetch_one(&f.pool)
    .await?;
    assert_eq!(gate, ("held".to_owned(), 2, true));
    assert!(matches!(
        f.gate.authorize_release(&f.scope, &f.grant).await,
        Err(StateError::Refused(MutationError::Held))
    ));
    assert!(matches!(
        f.reserve(1).await,
        Err(StateError::Refused(MutationError::Held))
    ));
    let gc = f.protected(None, Arc::default()).collector(f.blobs.clone());
    assert!(matches!(
        gc.pass(&f.scope).await,
        Err(
            forest_features::commands::write_terraform_state::Error::State(StateError::Refused(
                MutationError::Held
            ))
        )
    ));
    assert_eq!(f.blobs.get_verified(&f.scope, &published).await?, SEALED);
    Ok(())
}

async fn wait_for_blocked_query(pool: &PgPool, query_fragment: &str) -> anyhow::Result<()> {
    tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            let blocked: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM pg_stat_activity
                WHERE datname = current_database() AND pid <> pg_backend_pid()
                  AND wait_event_type = 'Lock' AND strpos(query, $1) > 0)",
            )
            .bind(query_fragment)
            .fetch_one(pool)
            .await?;
            if blocked {
                return Ok::<_, sqlx::Error>(());
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await??;
    Ok(())
}

async fn pause_legacy_body(pool: &PgPool) -> anyhow::Result<Transaction<'static, Postgres>> {
    let mut tx = pool.begin().await?;
    sqlx::query("LOCK TABLE terraform_states IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *tx)
        .await?;
    Ok(tx)
}

async fn assert_enrollment_waits(pool: &PgPool, locator: &str) -> anyhow::Result<()> {
    let mut tx = pool.begin().await?;
    sqlx::query("SET LOCAL lock_timeout = '250ms'")
        .execute(&mut *tx)
        .await?;
    let denied = register(&mut *tx, locator)
        .await
        .err()
        .expect("in-flight operation holds enrollment fence");
    let db = denied
        .downcast_ref::<sqlx::Error>()
        .and_then(sqlx::Error::as_database_error)
        .expect("PostgreSQL refusal");
    assert_eq!(db.code().as_deref(), Some("55P03"));
    assert!(db.message().contains("lock timeout"));
    tx.rollback().await?;
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires local PostgreSQL and NATS"]
async fn enrollment_waits_for_in_flight_legacy_get_and_post(pool: PgPool) -> anyhow::Result<()> {
    let state = native_state(&pool).await?;
    let store = state.terraform_state_store();
    sqlx::query(
        "INSERT INTO terraform_states (state_id, content) VALUES ('read-cutover', 'synthetic')",
    )
    .execute(&pool)
    .await?;
    // Pause evaluation of the body after the guard, not at statement planning.
    sqlx::raw_sql(
        "ALTER TABLE terraform_states RENAME TO fixture_legacy_states;
         CREATE FUNCTION fixture_pause_body(body TEXT) RETURNS TEXT LANGUAGE plpgsql VOLATILE AS $$
         BEGIN
             PERFORM pg_advisory_xact_lock_shared(42);
             RETURN body;
         END;
         $$;
         CREATE VIEW terraform_states AS
             SELECT state_id, id, fixture_pause_body(content) AS content FROM fixture_legacy_states;",
    ).execute(&pool).await?;
    let mut barrier = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(42)")
        .execute(&mut *barrier)
        .await?;
    let read = tokio::spawn(async move { store.get("read-cutover").await });
    wait_for_blocked_query(&pool, "SELECT content").await?;
    assert_enrollment_waits(&pool, "read-cutover").await?;
    barrier.commit().await?;
    assert_eq!(read.await??.as_deref(), Some("synthetic"));
    sqlx::raw_sql(
        "DROP VIEW terraform_states;
         ALTER TABLE fixture_legacy_states RENAME TO terraform_states;",
    )
    .execute(&pool)
    .await?;

    // Enrollment wins while a GET with an older statement snapshot is already waiting.
    let mut enrollment = pool.begin().await?;
    register(&mut *enrollment, "read-cutover").await?;
    let store = state.terraform_state_store();
    let read = tokio::spawn(async move { store.get("read-cutover").await });
    wait_for_blocked_query(&pool, "SELECT content").await?;
    enrollment.commit().await?;
    assert!(
        read.await?.is_err(),
        "legacy GET must see the newly committed locator"
    );

    sqlx::query(
        "INSERT INTO terraform_state_locks (state_id, lock_id) VALUES ('post-cutover', 'owned')",
    )
    .execute(&pool)
    .await?;
    let barrier = pause_legacy_body(&pool).await?;
    let store = state.terraform_state_store();
    let post = tokio::spawn(async move {
        store
            .add("post-cutover", "owned", "synthetic", "user:fixture")
            .await
    });
    wait_for_blocked_query(&pool, "INSERT INTO terraform_states").await?;
    assert_enrollment_waits(&pool, "post-cutover").await?;
    barrier.commit().await?;
    post.await??;
    assert_eq!(
        state
            .terraform_state_store()
            .get("post-cutover")
            .await?
            .as_deref(),
        Some("synthetic")
    );
    assert!(
        register(&pool, "post-cutover").await.is_err(),
        "enrollment cannot take a live legacy lock"
    );
    state
        .terraform_state_store()
        .force_unlock("post-cutover")
        .await?;
    register(&pool, "post-cutover").await?;
    assert!(
        state
            .terraform_state_store()
            .add("post-cutover", "owned", "new", "user:fixture")
            .await
            .is_err()
    );
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires local PostgreSQL and NATS"]
async fn flag_off_legacy_operations_keep_their_postgres_round_trip_counts(
    pool: PgPool,
) -> anyhow::Result<()> {
    sqlx::query("INSERT INTO terraform_states (state_id, content) VALUES ('legacy', 'synthetic')")
        .execute(&pool)
        .await?;
    let (_tap, counted_pool, cycles) = LostAck::count_postgres(&pool).await?;
    let mut state = native_state(&counted_pool).await?;
    state.config.protected_state_enabled = false;
    let store = state.terraform_state_store();
    let (credential, _) = store.operator_credential(
        "legacy",
        forest_domain::terraform_state::Scope::ReadWrite,
        "user:fixture",
        Duration::from_secs(60),
    );
    let credential = format!(
        "Basic {}",
        base64::Engine::encode(
            &base64::engine::general_purpose::STANDARD,
            format!("forest:{credential}"),
        )
    );
    for warm in [true, false] {
        let lock = r#"{"ID":"owned"}"#;
        assert_legacy_write_exchanges(&state, &cycles, warm, "/legacy/lock", &credential, lock, 4)
            .await;
        assert_legacy_write_exchanges(&state, &cycles, warm, "/legacy/lock", &credential, lock, 3)
            .await;
        let before = cycles.load(Ordering::Relaxed);
        let response = call(&state, Method::GET, "/legacy", &credential, "").await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            to_bytes(response.into_body(), 64).await?.as_ref(),
            b"synthetic"
        );
        if !warm {
            assert_eq!(
                cycles.load(Ordering::Relaxed) - before,
                1,
                "latest HTTP GET"
            );
        }

        let before = cycles.load(Ordering::Relaxed);
        let versions = store.versions("legacy", 10).await?;
        assert_eq!(versions.len(), if warm { 1 } else { 2 });
        if !warm {
            assert_eq!(cycles.load(Ordering::Relaxed) - before, 1, "version list");
        }

        let before = cycles.load(Ordering::Relaxed);
        assert_eq!(
            store.version("legacy", versions[0].0).await?.unwrap().2,
            "synthetic"
        );
        if !warm {
            assert_eq!(cycles.load(Ordering::Relaxed) - before, 1, "exact version");
        }

        let before = cycles.load(Ordering::Relaxed);
        assert_eq!(
            store.current_lock("legacy").await?.unwrap().lock_id,
            "owned"
        );
        if !warm {
            assert_eq!(cycles.load(Ordering::Relaxed) - before, 1, "lock read");
        }

        assert_legacy_write_exchanges(
            &state,
            &cycles,
            warm,
            "/legacy?ID=owned",
            &credential,
            "synthetic",
            4,
        )
        .await;
        assert_legacy_write_exchanges(
            &state,
            &cycles,
            warm,
            "/legacy/unlock",
            &credential,
            lock,
            3,
        )
        .await;
        assert_legacy_write_exchanges(
            &state,
            &cycles,
            warm,
            "/legacy/unlock",
            &credential,
            lock,
            4,
        )
        .await;
    }
    Ok(())
}

async fn assert_legacy_write_exchanges(
    state: &State,
    cycles: &AtomicUsize,
    warm: bool,
    route: &str,
    credential: &str,
    body: &str,
    expected: usize,
) {
    let before = cycles.load(Ordering::Relaxed);
    let response = call(state, Method::POST, route, credential, body).await;
    assert_eq!(response.status(), StatusCode::OK, "{route}");
    if !warm {
        assert_eq!(
            cycles.load(Ordering::Relaxed) - before,
            expected,
            "{route} {body}",
        );
    }
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires local PostgreSQL and NATS"]
async fn flag_off_legacy_extractors_reject_before_authentication(
    pool: PgPool,
) -> anyhow::Result<()> {
    let mut state = native_state(&pool).await?;
    state.config.protected_state_enabled = false;
    let router = TerraformV1Server::router(state);
    let oversized =
        axum::body::Bytes::from(vec![b'x'; forest_models::MAX_TERRAFORM_STATE_BYTES + 1]);

    // Query rejection wins even if the body is oversized.
    for (url, status) in [
        ("/legacy", StatusCode::BAD_REQUEST),
        ("/legacy?ID=a&lock_id=b", StatusCode::BAD_REQUEST),
        ("/legacy?ID=a", StatusCode::PAYLOAD_TOO_LARGE),
        ("/legacy/lock", StatusCode::PAYLOAD_TOO_LARGE),
        ("/legacy/unlock", StatusCode::PAYLOAD_TOO_LARGE),
    ] {
        let response = router
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri(url)
                    .body(Body::from(oversized.clone()))?,
            )
            .await?;
        assert_eq!(response.status(), status, "{url}");
    }
    for url in ["/legacy?ID=a", "/legacy/lock", "/legacy/unlock"] {
        let response = router
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri(url)
                    .body(Body::from("{}"))?,
            )
            .await?;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "{url}");
    }
    Ok(())
}

struct ForceGrant(Grant);

#[async_trait::async_trait]
impl StateAuthority for ForceGrant {
    async fn recheck(
        &self,
        conn: &mut PgConnection,
        scope_id: &str,
        operation: Operation,
    ) -> Result<Authorization, StateError> {
        if operation != Operation::ForceUnlock {
            return Err(StateError::Unauthorized);
        }
        let grant = sqlx::query_scalar::<_, Uuid>(
            "SELECT grant_id FROM fixture_force_grant WHERE scope_id = $1 AND actor = $2 FOR SHARE",
        )
        .bind(scope_id)
        .bind(self.0.0.actor)
        .fetch_optional(&mut *conn)
        .await?;
        let mut auth = self.0.recheck(conn, scope_id, operation).await?;
        auth.caller.grant = Some(grant.ok_or(StateError::Unauthorized)?);
        Ok(auth)
    }
}

#[async_trait::async_trait]
impl ForceUnlockAuthority for ForceGrant {
    async fn require_writer_excluded(
        &self,
        conn: &mut PgConnection,
        scope_id: &str,
        generation: Uuid,
    ) -> Result<(), StateError> {
        sqlx::query_scalar::<_, Uuid>(
            "SELECT generation FROM fixture_writer_lease
            WHERE scope_id = $1 AND generation = $2 AND expires_at <= clock_timestamp() FOR SHARE",
        )
        .bind(scope_id)
        .bind(generation)
        .fetch_optional(conn)
        .await?
        .map(|_| ())
        .ok_or(StateError::Unauthorized)
    }
}

async fn generation(f: &Fixture) -> Result<Uuid, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT (lock->>'generation')::uuid FROM terraform_protected_scopes WHERE scope_id = $1",
    )
    .bind(&f.scope)
    .fetch_one(&f.pool)
    .await
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires local PostgreSQL and versioned S3"]
async fn force_unlock_needs_the_separate_grant_exact_generation_and_excluded_writer(
    pool: PgPool,
) -> anyhow::Result<()> {
    let f = Fixture::new(pool).await?;
    sqlx::raw_sql("CREATE TABLE fixture_force_grant (scope_id TEXT PRIMARY KEY, actor UUID NOT NULL, grant_id UUID NOT NULL);
        CREATE TABLE fixture_writer_lease (scope_id TEXT NOT NULL, generation UUID PRIMARY KEY, expires_at TIMESTAMPTZ NOT NULL);")
        .execute(&f.pool).await?;
    f.lock().await?;
    let old = generation(&f).await?;
    f.gate.unlock(&f.scope, &f.grant, f.lock_id).await?;
    f.lock().await?;
    let current = generation(&f).await?;
    let other = Grant(Caller {
        credential: Uuid::now_v7(),
        ..f.grant.0
    });
    assert!(matches!(
        f.gate.unlock(&f.scope, &other, f.lock_id).await,
        Err(StateError::Refused(MutationError::WrongLock))
    ));
    let force = ForceGrant(other);
    assert!(matches!(
        f.gate
            .force_unlock(&f.scope, &force, f.lock_id, current)
            .await,
        Err(StateError::Unauthorized)
    ));
    sqlx::query("INSERT INTO fixture_force_grant VALUES ($1, $2, gen_random_uuid())")
        .bind(&f.scope)
        .bind(other.0.actor)
        .execute(&f.pool)
        .await?;
    sqlx::query("INSERT INTO fixture_writer_lease VALUES ($1, $2, clock_timestamp() - INTERVAL '1 second'), ($1, $3, clock_timestamp() + INTERVAL '1 minute')")
        .bind(&f.scope).bind(old).bind(current).execute(&f.pool).await?;
    assert!(matches!(
        f.gate.force_unlock(&f.scope, &force, f.lock_id, old).await,
        Err(StateError::Refused(MutationError::WrongLock))
    ));
    assert!(matches!(
        f.gate
            .force_unlock(&f.scope, &force, f.lock_id, current)
            .await,
        Err(StateError::Unauthorized)
    ));
    sqlx::query(
        "UPDATE fixture_writer_lease SET expires_at = clock_timestamp() WHERE generation = $1",
    )
    .bind(current)
    .execute(&f.pool)
    .await?;
    f.gate
        .force_unlock(&f.scope, &force, f.lock_id, current)
        .await?;
    let fact: Json<StateFact> = sqlx::query_scalar("SELECT payload FROM forest_outbox WHERE stream = $1 AND event_type = 'lock_released' ORDER BY seq DESC LIMIT 1")
        .bind(f.stream("terraform_state_mutation")).fetch_one(&f.pool).await?;
    assert!(
        matches!(fact.0, StateFact::LockReleased { generation, forced: true, .. } if generation == current)
    );
    f.lock().await?;
    Ok(())
}

struct ShortLease(
    Grant,
    Mutex<Option<tokio::sync::oneshot::Sender<DateTime<Utc>>>>,
);

#[async_trait::async_trait]
impl StateAuthority for ShortLease {
    async fn recheck(
        &self,
        conn: &mut PgConnection,
        scope_id: &str,
        operation: Operation,
    ) -> Result<Authorization, StateError> {
        let mut auth = self.0.recheck(conn, scope_id, operation).await?;
        // Start the short window at admission, not while the request is still waiting for a connection.
        let cutoff = sqlx::query_scalar("SELECT clock_timestamp() + INTERVAL '5 seconds'")
            .fetch_one(conn)
            .await?;
        auth.expires_at = auth.expires_at.min(cutoff);
        if let Some(started) = self.1.lock().unwrap().take() {
            let _ = started.send(auth.expires_at);
        }
        Ok(auth)
    }
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires local PostgreSQL and versioned S3"]
async fn a_read_waiting_on_the_audit_cursor_cannot_release_after_lease_expiry(
    pool: PgPool,
) -> anyhow::Result<()> {
    let f = Fixture::new(pool).await?;
    f.lock().await?;
    f.write(f.stage(1).await?).await?;
    let mut blocker = f.pool.begin().await?;
    sqlx::query("SELECT 1 FROM terraform_protected_fact_cursors WHERE scope_id = $1 AND category = 'terraform_state_audit' FOR UPDATE")
        .bind(&f.scope).fetch_one(&mut *blocker).await?;
    let (started, admission) = tokio::sync::oneshot::channel();
    let task = tokio::spawn({
        let gate = f.gate.clone();
        let scope = f.scope.clone();
        let grant = ShortLease(f.grant, Mutex::new(Some(started)));
        async move { gate.authorize_release(&scope, &grant).await }
    });
    let expires = tokio::time::timeout(Duration::from_secs(8), admission).await??;
    wait_for_blocked_query(&f.pool, "INSERT INTO terraform_protected_fact_cursors").await?;
    sqlx::query("SELECT pg_sleep(GREATEST(0, EXTRACT(EPOCH FROM $1::timestamptz - clock_timestamp())) + 0.01)")
        .bind(expires).execute(&mut *blocker).await?;
    blocker.commit().await?;
    assert!(matches!(task.await?, Err(StateError::Unauthorized)));
    let facts: i64 = sqlx::query_scalar("SELECT count(*) FROM forest_outbox WHERE stream = $1 AND event_type = 'plaintext_release_authorized'")
        .bind(f.stream("terraform_state_audit")).fetch_one(&f.pool).await?;
    assert_eq!(facts, 0);
    Ok(())
}
