use std::{
    collections::HashMap,
    net::SocketAddr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

use aws_sdk_s3::{
    Client,
    config::{BehaviorVersion, Credentials, Region},
    types::{BucketVersioningStatus, VersioningConfiguration},
};
use axum::{
    body::{Body, to_bytes},
    http::{HeaderMap, Method, Request, StatusCode},
    response::Response,
};
use bytes::Bytes;
use chrono::{DateTime, Utc};
use forest_domain::protected_terraform_state::{
    BlobRef, Caller, MutationError, Operation, Revision, StateFact,
};
use forest_features::commands::{
    relay_outbox::{EventTypes, OutboxRelay},
    write_terraform_state::{
        AttestedScope, ProtectedState, Providers, StateAuthorizer, StateClass,
    },
};
use forest_infrastructure::ports::{
    mire_append::{MireAppend, StreamAddress},
    state_blobs::{BlobError, StateBlobs},
    state_envelope::{ScopeKms, StateEnvelope},
};
use forest_persistence::{
    outbox::PgOutbox,
    terraform_state::{
        Authorization, ForceUnlockAuthority, Post, Staging, StateAuthority, StateError, StateGate,
    },
};
use forest_server::{
    State,
    destinations::terraformv1::{TerraformStateStoreState, TerraformV1Server},
};
use forest_state_envelope::{
    KekGeneration, KekRef, KekRing, Kms, KmsContext, KmsDecrypted, KmsEncrypted, KmsError, ScopeId,
};
use sha2::{Digest, Sha256};
use sqlx::{PgConnection, PgPool, types::Json};
use tokio::sync::Notify;
use tower::ServiceExt as _;
use uuid::Uuid;
use zeroize::Zeroizing;

mod fault_wire;
mod review_faults;

const SEALED: Bytes = Bytes::from_static(b"synthetic sealed object for boundary exercise");
const CREDENTIAL: &str = "Basic synthetic-protected-fixture";
const LOCATOR: &str = "protected-test";

#[derive(Clone, Copy)]
struct Grant(Caller);

#[async_trait::async_trait]
impl StateAuthority for Grant {
    async fn recheck(
        &self,
        conn: &mut PgConnection,
        scope_id: &str,
        _: Operation,
    ) -> Result<Authorization, StateError> {
        let (epoch, expires_at): (i64, DateTime<Utc>) = sqlx::query_as(
            "SELECT epoch, lease FROM fixture_lease WHERE scope_id = $1 AND actor = $2 AND NOT revoked FOR SHARE",
        ).bind(scope_id).bind(self.0.actor).fetch_optional(conn).await?.ok_or(StateError::Unauthorized)?;
        Ok(Authorization {
            caller: self.0,
            epoch,
            expires_at,
        })
    }
}

struct Authorizer {
    scope: String,
    grant: Grant,
}
impl StateAuthorizer for Authorizer {
    fn admit(
        &self,
        headers: &HeaderMap,
        scope_id: &str,
        _: Operation,
    ) -> Result<Box<dyn StateAuthority>, StateError> {
        if self.scope != scope_id
            || headers
                .get("authorization")
                .is_none_or(|value| value != CREDENTIAL)
        {
            return Err(StateError::Unauthorized);
        }
        Ok(Box::new(self.grant))
    }
}

const LOCAL_KMS_ARN: &str =
    "arn:aws:kms:eu-west-1:123456789012:key/00000000-0000-4000-8000-000000000001";
const LOCAL_KEK: KekRef<'static> = KekRef {
    id: "fixture-kek",
    version: "fixture-version",
};

#[derive(Default)]
struct FixtureKms {
    keys: Mutex<HashMap<Uuid, Zeroizing<[u8; 32]>>>,
    calls: AtomicUsize,
}

#[async_trait::async_trait]
impl Kms for FixtureKms {
    async fn encrypt(
        &self,
        arn: &str,
        _: &KmsContext<'_>,
        dek: &[u8; 32],
    ) -> Result<KmsEncrypted, KmsError> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        if arn != LOCAL_KMS_ARN {
            return Err(KmsError);
        }
        let id = Uuid::now_v7();
        self.keys.lock().unwrap().insert(id, Zeroizing::new(*dek));
        Ok(KmsEncrypted {
            key_arn: arn.to_owned(),
            ciphertext: id.as_bytes().to_vec(),
        })
    }

    async fn decrypt(
        &self,
        arn: &str,
        _: &KmsContext<'_>,
        ciphertext: &[u8],
    ) -> Result<KmsDecrypted, KmsError> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        if arn != LOCAL_KMS_ARN {
            return Err(KmsError);
        }
        let id = Uuid::from_slice(ciphertext).map_err(|_| KmsError)?;
        let dek = self
            .keys
            .lock()
            .unwrap()
            .get(&id)
            .cloned()
            .ok_or(KmsError)?;
        Ok(KmsDecrypted {
            key_arn: arn.to_owned(),
            dek,
        })
    }
}

struct FixtureRing(Zeroizing<[u8; 32]>);

impl KekRing for FixtureRing {
    fn current(&self) -> Option<KekGeneration<'_>> {
        Some(KekGeneration {
            reference: LOCAL_KEK,
            key: &self.0,
        })
    }

    fn readable(&self, reference: KekRef<'_>) -> Option<&Zeroizing<[u8; 32]>> {
        (reference == LOCAL_KEK).then_some(&self.0)
    }
}

fn envelope_scope(scope: &AttestedScope) -> ScopeId {
    ScopeId::from_uuids(
        scope.organisation_id,
        scope.environment_id,
        scope.project_id,
        scope.binding_id,
    )
}

async fn versioned_bucket() -> anyhow::Result<(Client, String)> {
    let address: SocketAddr = std::env::var("FOREST_STATE_TEST_S3_ADDR")?.parse()?;
    anyhow::ensure!(
        address.ip().is_loopback(),
        "the versioned storage fixture must be local"
    );
    let client = Client::from_conf(
        aws_sdk_s3::Config::builder()
            .behavior_version(BehaviorVersion::latest())
            .region(Region::new("us-east-1"))
            .credentials_provider(Credentials::new(
                std::env::var("S3_ACCESS_KEY")?,
                std::env::var("S3_SECRET_KEY")?,
                None,
                None,
                "local-s3-fixture",
            ))
            .endpoint_url(format!("http://{address}"))
            .force_path_style(true)
            .build(),
    );
    let bucket = format!("fixture-{}", Uuid::now_v7());
    client.create_bucket().bucket(&bucket).send().await?;
    client
        .put_bucket_versioning()
        .bucket(&bucket)
        .versioning_configuration(
            VersioningConfiguration::builder()
                .status(BucketVersioningStatus::Enabled)
                .build(),
        )
        .send()
        .await?;
    Ok((client, bucket))
}

async fn register(
    db: impl sqlx::PgExecutor<'_>,
    locator: &str,
) -> anyhow::Result<(String, AttestedScope)> {
    let scope = AttestedScope {
        organisation_id: Uuid::now_v7(),
        environment_id: Uuid::now_v7(),
        project_id: Uuid::now_v7(),
        binding_id: Uuid::now_v7(),
        writer_generation: Uuid::now_v7(),
    };
    let id = envelope_scope(&scope).as_str().to_owned();
    sqlx::query("WITH scope AS (INSERT INTO terraform_protected_scopes
        (binding_id, scope_id, organisation_id, environment_id, project_id, destination_id, class, status, writer_generation)
        VALUES ($1, $2, $3, $4, $5, gen_random_uuid(), 'nonprod', 'reconciled', $6) RETURNING binding_id)
        INSERT INTO terraform_protected_locators SELECT $7, binding_id FROM scope")
        .bind(scope.binding_id).bind(&id).bind(scope.organisation_id).bind(scope.environment_id)
        .bind(scope.project_id).bind(scope.writer_generation).bind(locator).execute(db).await?;
    Ok((id, scope))
}

struct Fixture {
    pool: PgPool,
    gate: StateGate,
    blobs: StateBlobs,
    client: Client,
    bucket: String,
    scope: String,
    attestation: AttestedScope,
    grant: Grant,
    lineage: Uuid,
    lock_id: Uuid,
}

impl Fixture {
    async fn new(pool: PgPool) -> anyhow::Result<Self> {
        let (scope, attestation) = register(&pool, LOCATOR).await?;
        let grant = Grant(Caller {
            actor: Uuid::now_v7(),
            credential: Uuid::now_v7(),
            grant: Some(Uuid::now_v7()),
            assignment: Some(Uuid::now_v7()),
            lease: Some(Uuid::now_v7()),
        });
        sqlx::query("CREATE TABLE fixture_lease (scope_id TEXT PRIMARY KEY, actor UUID NOT NULL, lease TIMESTAMPTZ NOT NULL,
                epoch BIGINT NOT NULL DEFAULT 1, revoked BOOL NOT NULL DEFAULT FALSE)")
            .execute(&pool).await?;
        sqlx::query("INSERT INTO fixture_lease (scope_id, actor, lease) VALUES ($1, $2, clock_timestamp() + INTERVAL '5 minutes')")
            .bind(&scope).bind(grant.0.actor).execute(&pool).await?;
        let (client, bucket) = versioned_bucket().await?;
        Ok(Self {
            gate: StateGate::new(pool.clone()),
            pool,
            blobs: StateBlobs::new(client.clone(), bucket.clone(), 8192),
            client,
            bucket,
            scope,
            attestation,
            grant,
            lineage: Uuid::now_v7(),
            lock_id: Uuid::now_v7(),
        })
    }

    fn stream(&self, category: &str) -> String {
        format!("{category}/{}", self.scope)
    }

    fn partition(&self) -> String {
        format!("project/{}", self.attestation.project_id)
    }

    async fn lock(&self) -> anyhow::Result<()> {
        assert!(
            self.gate
                .lock(&self.scope, &self.grant, self.lock_id)
                .await?
                .is_none()
        );
        Ok(())
    }

    async fn reserve(&self, serial: u64) -> Result<Option<Staging>, StateError> {
        self.gate
            .reserve(
                &self.scope,
                &self.grant,
                Post {
                    lock_id: self.lock_id,
                    writer_generation: self.attestation.writer_generation,
                    revision: Revision {
                        serial,
                        lineage: self.lineage,
                    },
                },
                move |_, lock| {
                    let mut tag = Sha256::new();
                    tag.update(lock.as_bytes());
                    tag.update(serial.to_be_bytes());
                    tag.finalize().into()
                },
            )
            .await
    }

    async fn stage(&self, serial: u64) -> anyhow::Result<Staging> {
        Ok(self.reserve(serial).await?.expect("new staging attempt"))
    }

    async fn write(&self, stage: Staging) -> anyhow::Result<BlobRef> {
        let blob = self.blobs.stage(&self.scope, stage.id, SEALED).await?;
        self.gate
            .commit_write(&self.grant, stage, blob.clone())
            .await?;
        Ok(blob)
    }

    fn key(&self, id: Uuid) -> String {
        format!("state/v2/{}/{id}", self.scope)
    }

    async fn versions(&self) -> Result<i64, sqlx::Error> {
        sqlx::query_scalar("SELECT count(*) FROM terraform_protected_versions WHERE scope_id = $1")
            .bind(&self.scope)
            .fetch_one(&self.pool)
            .await
    }

    async fn expire_attempt(&self, id: Uuid) -> anyhow::Result<()> {
        sqlx::query("UPDATE terraform_protected_attempts SET expires_at = clock_timestamp() - INTERVAL '8 days',
            collect_after = clock_timestamp() - INTERVAL '23 hours' WHERE scope_id = $1 AND id = $2")
            .bind(&self.scope).bind(id).execute(&self.pool).await?;
        Ok(())
    }

    fn protected(
        &self,
        additional: Option<(String, AttestedScope)>,
        kms: Arc<FixtureKms>,
    ) -> ProtectedState {
        self.protected_on(self.gate.clone(), additional, kms)
    }

    fn protected_on(
        &self,
        gate: StateGate,
        additional: Option<(String, AttestedScope)>,
        kms: Arc<FixtureKms>,
    ) -> ProtectedState {
        let mut scopes =
            HashMap::from([(self.scope.clone(), AttestedScope { ..self.attestation })]);
        scopes.extend(additional);
        ProtectedState::new(
            gate,
            Providers {
                blobs: self.blobs.clone(),
                class: StateClass::Nonprod,
                scopes,
                authorizer: Arc::new(Authorizer {
                    scope: self.scope.clone(),
                    grant: self.grant,
                }),
                codec: StateEnvelope::new(
                    kms,
                    Arc::new(FixtureRing(Zeroizing::new([74; 32]))),
                    [ScopeKms {
                        scope: envelope_scope(&self.attestation),
                        current_arn: LOCAL_KMS_ARN.to_owned(),
                        historical_arns: Vec::new(),
                    }],
                ),
                receipt_key: Zeroizing::new([43; 32]),
            },
        )
    }
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires local PostgreSQL and versioned S3"]
async fn only_one_concurrent_head_wins_and_only_the_current_receipt_replays(
    pool: PgPool,
) -> anyhow::Result<()> {
    let f = Fixture::new(pool).await?;
    f.lock().await?;
    let first = f.stage(1).await?;
    let second = f.stage(2).await?;
    let (a, b) = tokio::join!(f.write(first), f.write(second));
    let winner = match (a, b) {
        (Ok(_), Err(_)) => 1,
        (Err(_), Ok(_)) => 2,
        _ => anyhow::bail!("exactly one fenced write should commit"),
    };
    assert!(f.reserve(winner).await?.is_none());
    assert_eq!(f.versions().await?, 1);
    f.write(f.stage(3).await?).await?;
    assert!(matches!(f.reserve(winner).await, Err(StateError::Conflict)));
    assert_eq!(f.versions().await?, 2);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires local PostgreSQL and versioned S3"]
async fn stale_lock_expired_lease_and_old_epoch_cannot_publish(pool: PgPool) -> anyhow::Result<()> {
    let f = Fixture::new(pool).await?;
    f.lock().await?;
    let stale = f.stage(1).await?;
    let blob = f.blobs.stage(&f.scope, stale.id, SEALED).await?;
    f.gate.unlock(&f.scope, &f.grant, f.lock_id).await?;
    f.lock().await?;
    assert!(matches!(
        f.gate.commit_write(&f.grant, stale, blob).await,
        Err(StateError::Conflict)
    ));
    let expired = f.stage(1).await?;
    let blob = f.blobs.stage(&f.scope, expired.id, SEALED).await?;
    sqlx::query("UPDATE fixture_lease SET lease = clock_timestamp() - INTERVAL '1 second'")
        .execute(&f.pool)
        .await?;
    assert!(matches!(
        f.gate.commit_write(&f.grant, expired, blob).await,
        Err(StateError::Unauthorized)
    ));
    sqlx::query("UPDATE fixture_lease SET lease = clock_timestamp() + INTERVAL '5 minutes'")
        .execute(&f.pool)
        .await?;
    sqlx::query("UPDATE terraform_protected_scopes SET writer_generation = gen_random_uuid() WHERE scope_id = $1")
        .bind(&f.scope).execute(&f.pool).await?;
    assert!(matches!(
        f.reserve(1).await,
        Err(StateError::Refused(MutationError::Stale))
    ));
    sqlx::query(
        "UPDATE terraform_protected_scopes SET epoch = epoch + 1, lock = NULL WHERE scope_id = $1",
    )
    .bind(&f.scope)
    .execute(&f.pool)
    .await?;
    assert!(matches!(
        f.gate.lock(&f.scope, &f.grant, f.lock_id).await,
        Err(StateError::Unauthorized)
    ));
    assert_eq!(f.versions().await?, 0);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires local PostgreSQL and versioned S3"]
async fn put_failures_do_not_publish_and_recovery_pins_the_original_version(
    pool: PgPool,
) -> anyhow::Result<()> {
    let f = Fixture::new(pool).await?;
    f.lock().await?;
    let stage = f.stage(1).await?;
    assert!(matches!(
        f.blobs.stage(&f.scope, stage.id, Bytes::new()).await,
        Err(BlobError::Integrity)
    ));
    f.client
        .put_object()
        .bucket(&f.bucket)
        .key(f.key(stage.id))
        .body(Bytes::from(vec![b'x'; SEALED.len()]).into())
        .send()
        .await?;
    assert!(matches!(
        f.blobs.stage(&f.scope, stage.id, SEALED).await,
        Err(BlobError::Integrity)
    ));
    assert_eq!(f.versions().await?, 0);
    let stage = f.stage(1).await?;
    let key = f.key(stage.id);
    let put = f
        .client
        .put_object()
        .bucket(&f.bucket)
        .key(&key)
        .body(SEALED.into())
        .send()
        .await?;
    let original = f.write(stage).await?;
    assert_eq!(Some(original.version_id.as_str()), put.version_id());
    f.write(f.stage(2).await?).await?;
    f.client
        .put_object()
        .bucket(&f.bucket)
        .key(&key)
        .body(Bytes::from_static(b"newer object").into())
        .send()
        .await?;
    let Json(fact) = sqlx::query_scalar::<_, Json<StateFact>>(
        "SELECT payload FROM forest_outbox WHERE stream = $1 AND event_type = 'state_version_published' ORDER BY seq LIMIT 1",
    ).bind(f.stream("terraform_state_mutation")).fetch_one(&f.pool).await?;
    let StateFact::StateVersionPublished { version } = fact else {
        anyhow::bail!("missing publication fact")
    };
    assert_eq!(version.blob, original);
    assert!(f.blobs.get_verified(&f.scope, &version.blob).await? == SEALED);
    f.client
        .delete_object()
        .bucket(&f.bucket)
        .key(&key)
        .version_id(&original.version_id)
        .send()
        .await?;
    assert!(matches!(
        f.blobs.get_verified(&f.scope, &version.blob).await,
        Err(BlobError::Integrity)
    ));
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires local PostgreSQL and versioned S3"]
async fn commit_ack_lookup_distinguishes_rollback_commit_and_supersession(
    pool: PgPool,
) -> anyhow::Result<()> {
    let f = Fixture::new(pool).await?;
    f.lock().await?;
    let rejected = f.stage(1).await?;
    let fingerprint = rejected.fingerprint();
    sqlx::raw_sql("CREATE FUNCTION fail_publication() RETURNS TRIGGER LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'fixture deferred rejection'; END $$;
        CREATE CONSTRAINT TRIGGER fail_publication AFTER INSERT ON terraform_protected_receipts DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION fail_publication()")
        .execute(&f.pool).await?;
    let blob = f.blobs.stage(&f.scope, rejected.id, SEALED).await?;
    assert!(matches!(
        f.gate.commit_write(&f.grant, rejected, blob).await,
        Err(StateError::AmbiguousCommit)
    ));
    assert!(matches!(
        f.gate.resolve_commit(&f.scope, &fingerprint).await,
        Err(StateError::AmbiguousCommit)
    ));
    assert_eq!(f.versions().await?, 0);
    let facts = sqlx::query_scalar::<_, i64>(
        "SELECT count(*) FROM forest_outbox WHERE event_type = 'state_version_published'",
    )
    .fetch_one(&f.pool)
    .await?;
    assert_eq!(facts, 0);
    sqlx::query("DROP TRIGGER fail_publication ON terraform_protected_receipts")
        .execute(&f.pool)
        .await?;
    f.write(f.stage(1).await?).await?;
    f.gate.resolve_commit(&f.scope, &fingerprint).await?;
    assert!(f.reserve(1).await?.is_none());
    f.write(f.stage(2).await?).await?;
    assert!(matches!(
        f.gate.resolve_commit(&f.scope, &fingerprint).await,
        Err(StateError::Conflict)
    ));
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires local PostgreSQL and versioned S3"]
async fn gc_fences_expired_finalize_and_retries_only_the_pinned_version(
    pool: PgPool,
) -> anyhow::Result<()> {
    let f = Fixture::new(pool).await?;
    f.lock().await?;
    let committed = f.write(f.stage(1).await?).await?;
    let expired = f.stage(2).await?;
    let pending = f.stage(3).await?;
    let orphan = f.blobs.stage(&f.scope, expired.id, SEALED).await?;
    let retained = f.blobs.stage(&f.scope, pending.id, SEALED).await?;
    let gc = f.protected(None, Arc::default()).collector(f.blobs.clone());
    gc.pass(&f.scope).await?;
    assert!(f.blobs.get_verified(&f.scope, &orphan).await? == SEALED);
    f.expire_attempt(expired.id).await?;
    f.expire_attempt(committed.opaque_object_id).await?;
    let (collection, publish) = tokio::join!(
        gc.pass(&f.scope),
        f.gate.commit_write(&f.grant, expired, orphan.clone())
    );
    collection?;
    assert!(matches!(publish, Err(StateError::Conflict)));
    assert!(matches!(
        f.blobs.get_verified(&f.scope, &orphan).await,
        Err(BlobError::Integrity)
    ));
    for reference in [&retained, &committed] {
        assert!(f.blobs.get_verified(&f.scope, reference).await? == SEALED);
    }

    f.expire_attempt(pending.id).await?;
    assert_eq!(
        f.gate.claim_abandoned(&f.scope).await?,
        vec![(pending.id, None)]
    );
    f.gate
        .select_gc_version(&f.scope, pending.id, &retained.version_id)
        .await?;
    let key = f.key(pending.id);
    // The delete committed in S3, but the worker stopped before recording it in SQL.
    f.client
        .delete_object()
        .bucket(&f.bucket)
        .key(&key)
        .version_id(&retained.version_id)
        .send()
        .await?;
    let newer = f
        .client
        .put_object()
        .bucket(&f.bucket)
        .key(&key)
        .body(SEALED.into())
        .send()
        .await?;
    sqlx::query("UPDATE terraform_protected_attempts SET leased_until = NULL WHERE scope_id = $1 AND id = $2")
        .bind(&f.scope).bind(pending.id).execute(&f.pool).await?;
    gc.pass(&f.scope).await?;
    let surviving = f
        .client
        .head_object()
        .bucket(&f.bucket)
        .key(&key)
        .send()
        .await?;
    assert_eq!(surviving.version_id(), newer.version_id());
    assert_eq!(f.versions().await?, 1);
    Ok(())
}

struct SignaledGrant {
    grant: Grant,
    entered: Arc<Notify>,
}

#[async_trait::async_trait]
impl StateAuthority for SignaledGrant {
    async fn recheck(
        &self,
        conn: &mut PgConnection,
        scope_id: &str,
        op: Operation,
    ) -> Result<Authorization, StateError> {
        self.entered.notify_one();
        self.grant.recheck(conn, scope_id, op).await
    }
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires local PostgreSQL and versioned S3"]
async fn revoke_holding_the_authority_row_prevents_read_release(
    pool: PgPool,
) -> anyhow::Result<()> {
    let f = Fixture::new(pool).await?;
    f.lock().await?;
    f.write(f.stage(1).await?).await?;
    let mut revoker = f.pool.begin().await?;
    sqlx::query("UPDATE fixture_lease SET revoked = TRUE WHERE scope_id = $1")
        .bind(&f.scope)
        .execute(&mut *revoker)
        .await?;
    let entered = Arc::new(Notify::new());
    let task = tokio::spawn({
        let gate = f.gate.clone();
        let scope = f.scope.clone();
        let grant = SignaledGrant {
            grant: f.grant,
            entered: entered.clone(),
        };
        async move { gate.authorize_release(&scope, &grant).await }
    });
    tokio::time::timeout(std::time::Duration::from_secs(5), entered.notified()).await?;
    sqlx::query("SELECT 1 FROM terraform_protected_scopes WHERE scope_id = $1 FOR UPDATE NOWAIT")
        .bind(&f.scope)
        .execute(&mut *revoker)
        .await?;
    revoker.commit().await?;
    assert!(matches!(
        tokio::time::timeout(std::time::Duration::from_secs(5), task).await??,
        Err(StateError::Unauthorized)
    ));
    let facts = sqlx::query_scalar::<_, i64>(
        "SELECT count(*) FROM forest_outbox WHERE event_type = 'plaintext_release_authorized'",
    )
    .fetch_one(&f.pool)
    .await?;
    assert_eq!(facts, 0);
    Ok(())
}

struct ShortLockWait(Grant);

#[async_trait::async_trait]
impl StateAuthority for ShortLockWait {
    async fn recheck(
        &self,
        conn: &mut PgConnection,
        scope_id: &str,
        op: Operation,
    ) -> Result<Authorization, StateError> {
        sqlx::query("SET LOCAL lock_timeout = '250ms'")
            .execute(&mut *conn)
            .await?;
        self.0.recheck(conn, scope_id, op).await
    }
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires local PostgreSQL and versioned S3"]
async fn concurrent_shared_gate_stagers_cannot_commit_out_of_order(
    pool: PgPool,
) -> anyhow::Result<()> {
    let f = Fixture::new(pool).await?;
    f.lock().await?;
    let mut earlier = f.pool.begin().await?;
    f.grant
        .recheck(&mut earlier, &f.scope, Operation::Read)
        .await?;
    sqlx::query("SELECT 1 FROM terraform_protected_scopes WHERE scope_id = $1 FOR SHARE")
        .bind(&f.scope)
        .execute(&mut *earlier)
        .await?;
    sqlx::query(
        "SELECT 1 FROM terraform_protected_fact_cursors WHERE scope_id = $1
                 AND category = 'terraform_state_audit' FOR UPDATE",
    )
    .bind(&f.scope)
    .fetch_one(&mut *earlier)
    .await?;
    let result = f
        .gate
        .authorize_release(&f.scope, &ShortLockWait(f.grant))
        .await;
    assert!(
        matches!(result, Err(StateError::Database(sqlx::Error::Database(error)))
        if error.code().as_deref() == Some("55P03"))
    );
    earlier.commit().await?;

    let (a, b) = tokio::join!(
        f.gate.authorize_release(&f.scope, &f.grant),
        f.gate.authorize_release(&f.scope, &f.grant),
    );
    assert!(a?.is_none() && b?.is_none());
    let rows = sqlx::query_as::<_, (i64, String)>(
        "SELECT expected_version, event_type FROM forest_outbox WHERE stream = $1 ORDER BY seq",
    )
    .bind(f.stream("terraform_state_audit"))
    .fetch_all(&f.pool)
    .await?;
    let kinds = [
        "grant_used",
        "access_attempted",
        "response_completed",
        "access_attempted",
        "response_completed",
    ];
    assert_eq!(rows.len(), kinds.len());
    for ((version, kind), (expected, expected_kind)) in
        rows.iter().zip(kinds.into_iter().enumerate())
    {
        assert_eq!((*version, kind.as_str()), (expected as i64, expected_kind));
    }
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires local PostgreSQL and versioned S3"]
async fn state_facts_relay_to_separate_streams_and_continue_after_ack(
    pool: PgPool,
) -> anyhow::Result<()> {
    let f = Fixture::new(pool).await?;
    let events = mire::EventStore::new(f.pool.clone());
    events.migrate().await?;
    let mire = MireAppend::event_store(events);
    let outbox = PgOutbox::new(f.pool.clone());
    let partition = f.partition();
    let relay = OutboxRelay::new(
        outbox.clone(),
        mire.clone(),
        EventTypes::new(StateFact::EVENT_TYPES),
    )
    .for_partition(partition.clone());
    let mutation_name = f.stream("terraform_state_mutation");
    let audit_name = f.stream("terraform_state_audit");
    let mutation = StreamAddress {
        partition: &partition,
        stream: &mutation_name,
        category: "terraform_state_mutation",
    };
    let audit = StreamAddress {
        partition: &partition,
        stream: &audit_name,
        category: "terraform_state_audit",
    };

    f.lock().await?;
    f.write(f.stage(1).await?).await?;
    let staged = sqlx::query_as::<_, (Uuid, String, i64)>(
        "SELECT tenant_id, stream, expected_version FROM forest_outbox WHERE partition_key = $1 ORDER BY stream, seq",
    ).bind(&partition).fetch_all(&f.pool).await?;
    let staged: Vec<_> = staged
        .iter()
        .map(|(org, stream, version)| (*org, stream.as_str(), *version))
        .collect();
    assert_eq!(
        staged,
        [
            (f.attestation.organisation_id, audit.stream, 0),
            (f.attestation.organisation_id, audit.stream, 1),
            (f.attestation.organisation_id, mutation.stream, 0),
            (f.attestation.organisation_id, mutation.stream, 1),
        ]
    );
    assert_eq!(relay.drain().await?, 4);
    assert_eq!(outbox.backlog().await?.pending, 0);
    assert_eq!(
        (mire.version(mutation).await?, mire.version(audit).await?),
        (2, 2)
    );

    let read = f
        .gate
        .authorize_release(&f.scope, &f.grant)
        .await?
        .expect("published head");
    f.gate.finish_read(read.attempt, true).await?;
    f.gate.unlock(&f.scope, &f.grant, f.lock_id).await?;
    assert_eq!(relay.drain().await?, 6);
    assert_eq!(outbox.backlog().await?.pending, 0);
    assert_eq!(
        (mire.version(mutation).await?, mire.version(audit).await?),
        (3, 7)
    );
    Ok(())
}

fn assert_protected_workers(state: &State, expected: bool) -> anyhow::Result<()> {
    use clap::Parser as _;
    use forest_server::{cli::serve::ServeCommand, release_drain::ReleaseDrain};

    let serve = ServeCommand::try_parse_from(["serve"])?;
    let drain = ReleaseDrain::new(std::time::Duration::from_secs(60));
    let topology = serve.server(state, &drain, None, None).topology();
    for worker in [
        "forest-server/protected-state-gc",
        "forest-server/outbox-relay",
    ] {
        let registered = topology
            .stages
            .iter()
            .any(|stage| stage.components.iter().any(|name| name == worker));
        assert_eq!(registered, expected, "{worker}");
    }
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires local PostgreSQL, versioned S3 and NATS"]
async fn protected_admission_precedes_query_validation_and_reading_the_body(
    pool: PgPool,
) -> anyhow::Result<()> {
    let f = Fixture::new(pool.clone()).await?;
    let kms = Arc::new(FixtureKms::default());
    let state = native_state(&pool)
        .await?
        .with_protected_state(f.protected(None, kms.clone()), None);
    let router = TerraformV1Server::router(state);
    for url in [
        format!("/{LOCATOR}?ID=not-a-uuid"),
        format!("/{LOCATOR}/lock"),
        format!("/{LOCATOR}/unlock"),
    ] {
        let polls = Arc::new(AtomicUsize::new(0));
        let body = Body::from_stream(futures::stream::once({
            let polls = polls.clone();
            async move {
                polls.fetch_add(1, Ordering::Relaxed);
                Ok::<_, std::convert::Infallible>(Bytes::from_static(b"\xff"))
            }
        }));
        let response = router
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri(&url)
                    .body(body)?,
            )
            .await?;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "{url}");
        assert_eq!(polls.load(Ordering::Relaxed), 0, "{url}");
        let malformed = Request::builder()
            .method(Method::POST)
            .uri(&url)
            .header("authorization", CREDENTIAL)
            .body(Body::from(Bytes::from_static(b"\xff")))?;
        assert_eq!(
            router.clone().oneshot(malformed).await?.status(),
            StatusCode::BAD_REQUEST,
            "{url}"
        );
    }
    assert_eq!(kms.calls.load(Ordering::Relaxed), 0);
    Ok(())
}

async fn native_state(pool: &PgPool) -> anyhow::Result<State> {
    let mut config = super::fixtures::base_test_config();
    config.protected_state_enabled = true;
    mire::EventStore::new(pool.clone()).migrate().await?;
    State::with_migrated_pool(
        config,
        Arc::new(forest_server::dns::MockDnsResolver::new()),
        pool.clone(),
    )
    .await
}

async fn call(state: &State, method: Method, path: &str, credential: &str, body: &str) -> Response {
    TerraformV1Server::router(state.clone())
        .oneshot(
            Request::builder()
                .method(method)
                .uri(path)
                .header("authorization", credential)
                .body(Body::from(body.to_owned()))
                .unwrap(),
        )
        .await
        .unwrap()
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires local PostgreSQL, versioned S3 and NATS"]
async fn native_backend_commits_audit_before_decryption_and_never_falls_back_to_plaintext(
    pool: PgPool,
) -> anyhow::Result<()> {
    let f = Fixture::new(pool.clone()).await?;
    let kms = Arc::new(FixtureKms::default());
    let service = f.protected(
        Some(register(&pool, "other-organisation").await?),
        kms.clone(),
    );
    let mut state = native_state(&pool)
        .await?
        .with_protected_state(service, None);
    let legacy = |name: &str| {
        use base64::Engine as _;
        let (password, _) = state.terraform_state_store().operator_credential(
            name,
            forest_domain::terraform_state::Scope::ReadWrite,
            "user:fixture",
            std::time::Duration::from_secs(60),
        );
        format!(
            "Basic {}",
            base64::engine::general_purpose::STANDARD
                .encode(format!("forest-terraform-v1:{password}"))
        )
    };
    let old_scoped = legacy(LOCATOR);
    let old_unprotected = legacy("unprotected");
    let path = format!("/{LOCATOR}");
    let lock_url = format!("{path}/lock");
    let unlock_url = format!("{path}/unlock");
    let lock_id = f.lock_id;
    let lock = format!(r#"{{"ID":"{lock_id}"}}"#);
    let post = format!("{path}?ID={lock_id}");
    for (path, credential) in [
        (path.as_str(), old_scoped.as_str()),
        ("/other-organisation", CREDENTIAL),
    ] {
        assert_eq!(
            call(&state, Method::GET, path, credential, "")
                .await
                .status(),
            StatusCode::UNAUTHORIZED
        );
    }
    assert_eq!(kms.calls.load(Ordering::Relaxed), 0);
    assert_eq!(
        call(&state, Method::GET, &path, CREDENTIAL, "")
            .await
            .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        call(&state, Method::POST, &lock_url, CREDENTIAL, &lock)
            .await
            .status(),
        StatusCode::OK
    );
    let rival = format!(r#"{{"ID":"{}"}}"#, Uuid::now_v7());
    assert_eq!(
        call(&state, Method::POST, &lock_url, CREDENTIAL, &rival)
            .await
            .status(),
        StatusCode::CONFLICT
    );
    let body = format!(
        r#"{{ "version":4, "lineage":"{}", "serial":1, "fixture":"storage-audit-canary" }}"#,
        f.lineage
    );
    for _ in 0..2 {
        assert_eq!(
            call(&state, Method::POST, &post, CREDENTIAL, &body)
                .await
                .status(),
            StatusCode::OK
        );
    }
    assert_eq!(f.versions().await?, 1);
    sqlx::raw_sql("CREATE FUNCTION fail_audit() RETURNS TRIGGER LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'fixture audit rejection'; END $$;
        CREATE CONSTRAINT TRIGGER fail_audit AFTER INSERT ON forest_outbox DEFERRABLE INITIALLY DEFERRED
        FOR EACH ROW WHEN (NEW.event_type = 'plaintext_release_authorized') EXECUTE FUNCTION fail_audit()")
        .execute(&f.pool).await?;
    assert_eq!(
        call(&state, Method::GET, &path, CREDENTIAL, "")
            .await
            .status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert_eq!(kms.calls.load(Ordering::Relaxed), 1);
    sqlx::query("DROP TRIGGER fail_audit ON forest_outbox")
        .execute(&f.pool)
        .await?;
    let response = call(&state, Method::GET, &path, CREDENTIAL, "").await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers().get("cache-control").unwrap(), "no-store");
    let latest = sqlx::query_scalar::<_, String>(
        "SELECT event_type FROM forest_outbox WHERE stream = $1 ORDER BY seq DESC LIMIT 1",
    )
    .bind(f.stream("terraform_state_audit"))
    .fetch_one(&f.pool)
    .await?;
    assert_eq!(latest, "plaintext_release_authorized");
    assert!(to_bytes(response.into_body(), 4096).await?.as_ref() == body.as_bytes());
    let latest = sqlx::query_scalar::<_, String>(
        "SELECT event_type FROM forest_outbox WHERE stream = $1 ORDER BY seq DESC LIMIT 1",
    )
    .bind(f.stream("terraform_state_audit"))
    .fetch_one(&f.pool)
    .await?;
    assert_eq!(latest, "response_completed");
    assert_eq!(
        call(&state, Method::POST, &unlock_url, CREDENTIAL, &lock)
            .await
            .status(),
        StatusCode::OK
    );
    let leaked = sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(
        SELECT 1 FROM forest_outbox AS o WHERE to_jsonb(o)::text LIKE $1
        UNION ALL SELECT 1 FROM terraform_protected_scopes AS s WHERE to_jsonb(s)::text LIKE $1
        UNION ALL SELECT 1 FROM terraform_protected_attempts AS a WHERE to_jsonb(a)::text LIKE $1
        UNION ALL SELECT 1 FROM terraform_protected_versions AS v WHERE to_jsonb(v)::text LIKE $1
        UNION ALL SELECT 1 FROM terraform_protected_receipts AS r WHERE to_jsonb(r)::text LIKE $1)",
    )
    .bind("%storage-audit-canary%")
    .fetch_one(&f.pool)
    .await?;
    assert!(!leaked);
    let (record, version): (Uuid, String) = sqlx::query_as(
        "SELECT id, version_id FROM terraform_protected_versions WHERE scope_id = $1",
    )
    .bind(&f.scope)
    .fetch_one(&f.pool)
    .await?;
    f.client
        .delete_object()
        .bucket(&f.bucket)
        .key(f.key(record))
        .version_id(version)
        .send()
        .await?;
    assert_eq!(
        call(&state, Method::GET, &path, CREDENTIAL, "")
            .await
            .status(),
        StatusCode::INTERNAL_SERVER_ERROR
    );
    let dormant_pool =
        sqlx::postgres::PgPoolOptions::new().connect_lazy_with((*pool.connect_options()).clone());
    dormant_pool.close().await;
    let service = f.protected_on(StateGate::new(dormant_pool), None, kms.clone());
    let collector = service.collector(f.blobs.clone());
    state.config.protected_state_gc_enabled = true;
    state = state.with_protected_state(service, Some(collector));
    assert_protected_workers(&state, true)?;
    state.config.protected_state_enabled = false;
    assert_protected_workers(&state, false)?;
    for (method, url, body) in [
        (Method::GET, &path, ""),
        (Method::POST, &post, body.as_str()),
        (Method::POST, &lock_url, lock.as_str()),
        (Method::POST, &unlock_url, lock.as_str()),
    ] {
        assert_eq!(
            call(&state, method, url, &old_scoped, body).await.status(),
            StatusCode::SERVICE_UNAVAILABLE
        );
    }
    let legacy_body = r#"{"fixture":"unprotected"}"#;
    assert_eq!(
        call(
            &state,
            Method::POST,
            "/unprotected/lock",
            &old_unprotected,
            &lock
        )
        .await
        .status(),
        StatusCode::OK
    );
    assert_eq!(
        call(
            &state,
            Method::POST,
            &format!("/unprotected?ID={lock_id}"),
            &old_unprotected,
            legacy_body
        )
        .await
        .status(),
        StatusCode::OK
    );
    let legacy_response = call(&state, Method::GET, "/unprotected", &old_unprotected, "").await;
    assert_eq!(legacy_response.status(), StatusCode::OK);
    assert!(to_bytes(legacy_response.into_body(), 4096).await?.as_ref() == legacy_body.as_bytes());
    assert_eq!(
        call(
            &state,
            Method::POST,
            "/unprotected/unlock",
            &old_unprotected,
            &lock
        )
        .await
        .status(),
        StatusCode::OK
    );
    assert_eq!(kms.calls.load(Ordering::Relaxed), 2);
    Ok(())
}
