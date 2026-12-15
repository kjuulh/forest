use chrono::{DateTime, Utc};
use forest_domain::protected_terraform_state::{
    AccessRecord, BlobRef, Caller, Lock, MutationError, Operation, Revision, StateFact, Version,
    WriteFence,
};
use sqlx::{PgConnection, PgExecutor, PgPool, Postgres, Transaction, types::Json};
use uuid::Uuid;

use crate::outbox::{self, StageError, Staged};

mod port;
pub use port::{Fingerprint, StateGate, StateGatePort};

#[derive(Debug, thiserror::Error)]
pub enum StateError {
    #[error(transparent)]
    Refused(#[from] MutationError),
    #[error("operation is not authorized for protected state")]
    Unauthorized,
    #[error("protected state no longer matches the staged operation")]
    Conflict,
    #[error("protected state commit could not be confirmed")]
    AmbiguousCommit,
    #[error("protected state metadata is unavailable")]
    Database(#[from] sqlx::Error),
    #[error("protected state reference failed integrity verification")]
    Integrity,
    #[error("protected state audit staging failed")]
    Outbox(#[from] StageError),
}

pub struct Authorization {
    pub caller: Caller,
    pub epoch: i64,
    pub expires_at: DateTime<Utc>,
}

#[async_trait::async_trait]
pub trait StateAuthority: Send + Sync {
    /// Lock the bound grant or assignment before the execution target and state gate. A revoker
    /// takes the conflicting authority lock first. Read the expiry without using a worker clock.
    async fn recheck(
        &self,
        conn: &mut PgConnection,
        scope_id: &str,
        operation: Operation,
    ) -> Result<Authorization, StateError>;
}

#[async_trait::async_trait]
pub trait ForceUnlockAuthority: StateAuthority {
    /// Prove and lock the exclusion of the writer of this exact lock generation, before
    /// taking the state gate. An authority that cannot exclude the writer must refuse.
    async fn require_writer_excluded(
        &self,
        conn: &mut PgConnection,
        scope_id: &str,
        lock_generation: Uuid,
    ) -> Result<(), StateError>;
}

#[derive(sqlx::FromRow)]
pub struct Locator {
    pub organisation_id: Uuid,
    pub environment_id: Uuid,
    pub project_id: Uuid,
    pub binding_id: Uuid,
    pub scope_id: String,
    pub class: String,
    pub active: bool,
}

pub async fn resolve_locator(
    db: impl PgExecutor<'_>,
    state_id: &str,
) -> Result<Option<Locator>, sqlx::Error> {
    sqlx::query_as(
        "SELECT s.organisation_id, s.environment_id, s.project_id, s.binding_id, s.scope_id,
                s.class, s.status = 'reconciled' AS active
         FROM terraform_protected_locators l JOIN terraform_protected_scopes s USING (binding_id)
         WHERE l.state_id = $1",
    )
    .bind(state_id)
    .fetch_optional(db)
    .await
}

/// Call in the transaction that reads or changes a legacy body or lock.
pub async fn legacy_locator_available(
    db: impl PgExecutor<'_>,
    state_id: &str,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar("SELECT terraform_legacy_locator_available($1)")
        .bind(state_id)
        .fetch_one(db)
        .await
}

pub struct Post {
    pub lock_id: Uuid,
    pub writer_generation: Uuid,
    pub revision: Revision,
}

pub struct Staging {
    pub scope_id: String,
    pub id: Uuid,
    lock_id: Uuid,
    caller: Caller,
    fingerprint: [u8; 32],
    fence: WriteFence,
    revision: Revision,
}

impl Staging {
    pub fn fingerprint(&self) -> [u8; 32] {
        self.fingerprint
    }
}

pub struct ReadAttempt {
    scope_id: String,
    project_id: Uuid,
    epoch: i64,
    access: AccessRecord,
}

pub struct AuthorizedRead {
    pub version: Version,
    pub attempt: ReadAttempt,
}

#[derive(sqlx::FromRow)]
struct GateRow {
    organisation_id: Uuid,
    project_id: Uuid,
    active: bool,
    epoch: i64,
    writer_generation: Uuid,
    head_id: Option<Uuid>,
    lock: Option<Json<Lock>>,
}

impl GateRow {
    fn current_lock(&self) -> Option<Lock> {
        self.lock.as_ref().map(|lock| lock.0)
    }

    fn write_fence(&self, id: Uuid, owner: Uuid) -> Result<WriteFence, MutationError> {
        let lock = self
            .current_lock()
            .filter(|lock| lock.id == id && lock.owner == owner)
            .ok_or(MutationError::WrongLock)?;
        Ok(WriteFence {
            epoch: self.epoch,
            writer_generation: self.writer_generation,
            lock_generation: lock.generation,
            expected_head: self.head_id,
        })
    }
}

struct AuthorizedGate {
    tx: Transaction<'static, Postgres>,
    row: GateRow,
    caller: Caller,
    now: DateTime<Utc>,
    expires_at: DateTime<Utc>,
}

struct PgStateGate {
    pool: PgPool,
}

impl PgStateGate {
    async fn authorized(
        &self,
        scope_id: &str,
        authority: &dyn StateAuthority,
        op: Operation,
    ) -> Result<AuthorizedGate, StateError> {
        let mut tx = self.pool.begin().await?;
        let auth = authority.recheck(&mut tx, scope_id, op).await?;
        Self::lock_authorized(tx, scope_id, op, auth).await
    }

    async fn lock_authorized(
        mut tx: Transaction<'static, Postgres>,
        scope_id: &str,
        op: Operation,
        auth: Authorization,
    ) -> Result<AuthorizedGate, StateError> {
        // The execution target is locked after authority and before the C1 child.
        let row = active_gate(&mut tx, scope_id, op == Operation::Read).await?;
        let now = db_time(&mut tx).await?;
        if row.epoch != auth.epoch || auth.expires_at <= now {
            return Err(StateError::Unauthorized);
        }
        Ok(AuthorizedGate {
            tx,
            row,
            caller: auth.caller,
            now,
            expires_at: auth.expires_at,
        })
    }
}

#[async_trait::async_trait]
impl StateGatePort for PgStateGate {
    async fn resolve(&self, state_id: &str) -> Result<Option<Locator>, StateError> {
        Ok(resolve_locator(&self.pool, state_id).await?)
    }

    async fn hold_after_restore(&self, scope_id: &str) -> Result<(), StateError> {
        let updated = sqlx::query("UPDATE terraform_protected_scopes
            SET status = 'held', epoch = epoch + 1, lock = NULL, writer_generation = gen_random_uuid()
            WHERE scope_id = $1")
            .bind(scope_id).execute(&self.pool).await?.rows_affected();
        if updated == 0 {
            return Err(MutationError::Held.into());
        }
        Ok(())
    }

    async fn reserve(
        &self,
        scope_id: &str,
        auth: &dyn StateAuthority,
        post: Post,
        fingerprint: &Fingerprint<'_>,
    ) -> Result<Option<Staging>, StateError> {
        let mut gate = self.authorized(scope_id, auth, Operation::Write).await?;
        let fence = gate.row.write_fence(post.lock_id, gate.caller.credential)?;
        if fence.writer_generation != post.writer_generation {
            return Err(MutationError::Stale.into());
        }
        let fingerprint = fingerprint(gate.caller.credential, fence.lock_generation);
        if receipt(&mut gate.tx, scope_id, &fingerprint).await? {
            return Ok(None);
        }
        validate_revision(&mut gate.tx, scope_id, fence.expected_head, post.revision).await?;
        let id = Uuid::now_v7();
        let expires_at = gate.now + chrono::Duration::minutes(5);
        sqlx::query("INSERT INTO terraform_protected_attempts (scope_id, id, epoch, expires_at, collect_after) VALUES ($1, $2, $3, $4, $5)")
            .bind(scope_id).bind(id).bind(fence.epoch).bind(expires_at).bind(expires_at + chrono::Duration::days(7)).execute(&mut *gate.tx).await?;
        gate.tx.commit().await?;
        Ok(Some(Staging {
            scope_id: scope_id.to_owned(),
            id,
            lock_id: post.lock_id,
            caller: gate.caller,
            fingerprint,
            fence,
            revision: post.revision,
        }))
    }

    async fn can_stage(&self, stage: &Staging) -> Result<bool, StateError> {
        Ok(sqlx::query_scalar("SELECT EXISTS(
            SELECT 1 FROM terraform_protected_attempts a JOIN terraform_protected_scopes s USING (scope_id, epoch)
            WHERE a.scope_id = $1 AND a.id = $2 AND a.epoch = $3 AND a.status = 'pending'
              AND s.status = 'reconciled' AND a.expires_at > clock_timestamp())")
            .bind(&stage.scope_id).bind(stage.id).bind(stage.fence.epoch).fetch_one(&self.pool).await?)
    }

    async fn commit_write(
        &self,
        auth: &dyn StateAuthority,
        stage: Staging,
        blob: BlobRef,
    ) -> Result<(), StateError> {
        let scope_id = &stage.scope_id;
        let mut gate = self.authorized(scope_id, auth, Operation::Write).await?;
        let current = check_staging_authority(&gate, &stage)?;
        if receipt(&mut gate.tx, scope_id, &stage.fingerprint).await? {
            return Ok(());
        }
        if current.expected_head != stage.fence.expected_head {
            return Err(MutationError::Stale.into());
        }
        if stage.id != blob.opaque_object_id {
            return Err(StateError::Integrity);
        }
        let version = Version {
            id: stage.id,
            revision: stage.revision,
            created_at: gate.now,
            blob,
        };
        publish_rows(
            &mut gate.tx,
            scope_id,
            &version,
            gate.row.epoch,
            &stage.fingerprint,
        )
        .await?;
        stage_change(
            &mut gate,
            scope_id,
            Operation::Write,
            StateFact::StateVersionPublished { version },
        )
        .await?;
        if gate.tx.commit().await.is_err() {
            return self.resolve_commit(scope_id, &stage.fingerprint).await;
        }
        Ok(())
    }

    async fn resolve_commit(
        &self,
        scope_id: &str,
        fingerprint: &[u8; 32],
    ) -> Result<(), StateError> {
        let mut conn = self
            .pool
            .acquire()
            .await
            .map_err(|_| StateError::AmbiguousCommit)?;
        match receipt(&mut conn, scope_id, fingerprint).await {
            Ok(true) => Ok(()),
            Err(StateError::Conflict) => Err(StateError::Conflict),
            _ => Err(StateError::AmbiguousCommit),
        }
    }

    async fn lock(
        &self,
        scope_id: &str,
        auth: &dyn StateAuthority,
        id: Uuid,
    ) -> Result<Option<Lock>, StateError> {
        let mut gate = self.authorized(scope_id, auth, Operation::Lock).await?;
        if let Some(lock) = gate.row.current_lock() {
            return Ok((lock.id != id || lock.owner != gate.caller.credential).then_some(lock));
        }
        let lock = Lock {
            id,
            owner: gate.caller.credential,
            generation: Uuid::now_v7(),
            created_at: gate.now,
        };
        set_lock(&mut gate.tx, scope_id, Some(lock)).await?;
        let fact = StateFact::LockAcquired {
            id,
            generation: lock.generation,
            actor: gate.caller.actor,
        };
        stage_change(&mut gate, scope_id, Operation::Lock, fact).await?;
        gate.tx
            .commit()
            .await
            .map_err(|_| StateError::AmbiguousCommit)?;
        Ok(None)
    }

    async fn unlock(
        &self,
        scope_id: &str,
        auth: &dyn StateAuthority,
        id: Uuid,
    ) -> Result<(), StateError> {
        let gate = self.authorized(scope_id, auth, Operation::Unlock).await?;
        let Some(lock) = gate.row.current_lock() else {
            return Ok(());
        };
        if lock.id != id || lock.owner != gate.caller.credential {
            return Err(MutationError::WrongLock.into());
        }
        release_lock(gate, scope_id, lock, Operation::Unlock).await
    }

    async fn force_unlock(
        &self,
        scope_id: &str,
        authority: &dyn ForceUnlockAuthority,
        id: Uuid,
        generation: Uuid,
    ) -> Result<(), StateError> {
        let op = Operation::ForceUnlock;
        let mut tx = self.pool.begin().await?;
        let auth = authority.recheck(&mut tx, scope_id, op).await?;
        if auth.caller.grant.is_none() {
            return Err(StateError::Unauthorized);
        }
        authority
            .require_writer_excluded(&mut tx, scope_id, generation)
            .await?;
        let gate = Self::lock_authorized(tx, scope_id, op, auth).await?;
        let lock = gate
            .row
            .current_lock()
            .filter(|lock| (lock.id, lock.generation) == (id, generation))
            .ok_or(MutationError::WrongLock)?;
        release_lock(gate, scope_id, lock, op).await
    }

    async fn authorize_release(
        &self,
        scope_id: &str,
        auth: &dyn StateAuthority,
    ) -> Result<Option<AuthorizedRead>, StateError> {
        let mut gate = self.authorized(scope_id, auth, Operation::Read).await?;
        let access = AccessRecord {
            attempt_id: Uuid::now_v7(),
            actor: gate.caller.actor,
            version_id: gate.row.head_id,
        };
        let attempt = ReadAttempt {
            scope_id: scope_id.to_owned(),
            project_id: gate.row.project_id,
            epoch: gate.row.epoch,
            access: access.clone(),
        };
        let mut facts = vec![StateFact::AccessAttempted {
            access: access.clone(),
        }];
        let read = if let Some(id) = gate.row.head_id {
            let version = load_version(&mut gate.tx, scope_id, id).await?;
            if let Some(grant) = grant_used(gate.caller, Operation::Read) {
                facts.push(grant);
            }
            facts.push(StateFact::PlaintextReleaseAuthorized { access });
            Some(AuthorizedRead { version, attempt })
        } else {
            facts.push(StateFact::ResponseCompleted { access });
            None
        };
        stage_facts(&mut gate.tx, &gate.row, scope_id, FactStream::Audit, &facts).await?;
        if gate.expires_at <= db_time(&mut gate.tx).await? {
            return Err(StateError::Unauthorized);
        }
        gate.tx
            .commit()
            .await
            .map_err(|_| StateError::AmbiguousCommit)?;
        Ok(read)
    }

    async fn finish_read(&self, attempt: ReadAttempt, completed: bool) -> Result<(), StateError> {
        let mut tx = self.pool.begin().await?;
        let row = active_gate(&mut tx, &attempt.scope_id, true).await?;
        if row.epoch != attempt.epoch || row.project_id != attempt.project_id {
            return Err(StateError::Conflict);
        }
        let access = attempt.access;
        let fact = if completed {
            StateFact::ResponseCompleted { access }
        } else {
            StateFact::ResponseAborted { access }
        };
        stage_facts(&mut tx, &row, &attempt.scope_id, FactStream::Audit, &[fact]).await?;
        tx.commit().await.map_err(|_| StateError::AmbiguousCommit)
    }

    async fn claim_abandoned(
        &self,
        scope_id: &str,
    ) -> Result<Vec<(Uuid, Option<String>)>, StateError> {
        let mut tx = self.pool.begin().await?;
        let gate = active_gate(&mut tx, scope_id, false).await?;
        let rows = sqlx::query_as("WITH candidates AS (
            SELECT id FROM terraform_protected_attempts WHERE scope_id = $1 AND collect_after <= clock_timestamp()
              AND expires_at <= clock_timestamp() AND status IN ('pending', 'collecting')
              AND epoch = $2 AND (leased_until IS NULL OR leased_until <= clock_timestamp())
            ORDER BY collect_after, id LIMIT 10 FOR UPDATE SKIP LOCKED
        ) UPDATE terraform_protected_attempts a SET status = 'collecting', leased_until = clock_timestamp() + INTERVAL '15 minutes'
          FROM candidates c WHERE a.scope_id = $1 AND a.id = c.id RETURNING a.id, a.gc_version_id")
            .bind(scope_id).bind(gate.epoch).fetch_all(&mut *tx).await?;
        tx.commit().await?;
        Ok(rows)
    }

    async fn select_gc_version(
        &self,
        scope_id: &str,
        id: Uuid,
        version: &str,
    ) -> Result<Option<String>, StateError> {
        let mut tx = self.pool.begin().await?;
        let gate = active_gate(&mut tx, scope_id, false).await?;
        let pinned = sqlx::query_scalar(
            "UPDATE terraform_protected_attempts SET gc_version_id = COALESCE(gc_version_id, $3)
            WHERE scope_id = $1 AND id = $2 AND epoch = $4 AND status = 'collecting' RETURNING gc_version_id",
        )
        .bind(scope_id)
        .bind(id)
        .bind(version)
        .bind(gate.epoch)
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(pinned)
    }

    async fn finish_gc(&self, scope_id: &str, id: Uuid, version: &str) -> Result<(), StateError> {
        let mut tx = self.pool.begin().await?;
        let gate = active_gate(&mut tx, scope_id, false).await?;
        sqlx::query(
            "UPDATE terraform_protected_attempts SET status = 'collected', leased_until = NULL
            WHERE scope_id = $1 AND id = $2 AND gc_version_id = $3 AND epoch = $4 AND status = 'collecting'",
        )
        .bind(scope_id)
        .bind(id)
        .bind(version)
        .bind(gate.epoch)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }
}

async fn release_lock(
    mut gate: AuthorizedGate,
    scope_id: &str,
    lock: Lock,
    op: Operation,
) -> Result<(), StateError> {
    set_lock(&mut gate.tx, scope_id, None).await?;
    let fact = StateFact::LockReleased {
        id: lock.id,
        generation: lock.generation,
        actor: gate.caller.actor,
        forced: op == Operation::ForceUnlock,
    };
    stage_change(&mut gate, scope_id, op, fact).await?;
    gate.tx
        .commit()
        .await
        .map_err(|_| StateError::AmbiguousCommit)
}

async fn stage_change(
    gate: &mut AuthorizedGate,
    scope_id: &str,
    op: Operation,
    fact: StateFact,
) -> Result<(), StateError> {
    stage_facts(
        &mut gate.tx,
        &gate.row,
        scope_id,
        FactStream::Mutation,
        &[fact],
    )
    .await?;
    if let Some(grant) = grant_used(gate.caller, op) {
        stage_facts(
            &mut gate.tx,
            &gate.row,
            scope_id,
            FactStream::Audit,
            &[grant],
        )
        .await?;
    }
    Ok(())
}

fn check_staging_authority(
    gate: &AuthorizedGate,
    stage: &Staging,
) -> Result<WriteFence, StateError> {
    if gate.caller != stage.caller {
        return Err(StateError::Unauthorized);
    }
    let current = gate
        .row
        .write_fence(stage.lock_id, gate.caller.credential)?;
    if current.epoch != stage.fence.epoch
        || current.writer_generation != stage.fence.writer_generation
        || current.lock_generation != stage.fence.lock_generation
    {
        return Err(StateError::Conflict);
    }
    Ok(current)
}

#[derive(Clone, Copy)]
enum FactStream {
    Mutation,
    Audit,
}

impl FactStream {
    fn category(self) -> &'static str {
        match self {
            Self::Mutation => "terraform_state_mutation",
            Self::Audit => "terraform_state_audit",
        }
    }
}

async fn stage_facts(
    tx: &mut Transaction<'_, Postgres>,
    gate: &GateRow,
    scope_id: &str,
    stream: FactStream,
    facts: &[StateFact],
) -> Result<(), StateError> {
    let category = stream.category();
    let partition_key = format!("project/{}", gate.project_id);
    let stream = format!("{category}/{scope_id}");
    let count = i64::try_from(facts.len()).map_err(|_| StateError::Integrity)?;
    // Serialize the audit cursor after the gate without upgrading a reader's shared lock.
    let end: i64 = sqlx::query_scalar(
        "INSERT INTO terraform_protected_fact_cursors (scope_id, category, version) VALUES ($1, $2, $3)
         ON CONFLICT (scope_id, category) DO UPDATE SET version = terraform_protected_fact_cursors.version + EXCLUDED.version
         RETURNING version",
    ).bind(scope_id).bind(category).bind(count).fetch_one(&mut **tx).await?;
    for (expected_version, fact) in ((end - count)..end).zip(facts) {
        let payload = serde_json::to_value(fact).map_err(|_| StateError::Integrity)?;
        let event_type = payload["type"].as_str().ok_or(StateError::Integrity)?;
        let identity = format!("{stream}/{}/{expected_version}", gate.epoch);
        outbox::stage(
            tx,
            &Staged {
                id: Uuid::new_v5(&Uuid::NAMESPACE_OID, identity.as_bytes()),
                tenant_id: gate.organisation_id,
                partition_key: &partition_key,
                stream: &stream,
                category,
                expected_version: Some(expected_version),
                event_type,
                payload: &payload,
            },
        )
        .await?;
    }
    Ok(())
}

fn grant_used(caller: Caller, operation: Operation) -> Option<StateFact> {
    caller.grant.map(|grant| StateFact::GrantUsed {
        grant,
        actor: caller.actor,
        operation,
    })
}

async fn db_time(conn: &mut PgConnection) -> Result<DateTime<Utc>, sqlx::Error> {
    sqlx::query_scalar("SELECT clock_timestamp()")
        .fetch_one(conn)
        .await
}

async fn active_gate(
    conn: &mut PgConnection,
    scope_id: &str,
    shared: bool,
) -> Result<GateRow, StateError> {
    let gate = lock_gate(conn, scope_id, shared).await?;
    if !gate.active {
        return Err(MutationError::Held.into());
    }
    Ok(gate)
}

async fn lock_gate(
    conn: &mut PgConnection,
    scope_id: &str,
    shared: bool,
) -> Result<GateRow, StateError> {
    let sql = if shared {
        "SELECT organisation_id, project_id, status = 'reconciled' AS active, epoch, writer_generation, head_id, lock
         FROM terraform_protected_scopes WHERE scope_id = $1 FOR SHARE"
    } else {
        "SELECT organisation_id, project_id, status = 'reconciled' AS active, epoch, writer_generation, head_id, lock
         FROM terraform_protected_scopes WHERE scope_id = $1 FOR UPDATE"
    };
    sqlx::query_as(sql)
        .bind(scope_id)
        .fetch_optional(conn)
        .await?
        .ok_or(MutationError::Held.into())
}

async fn validate_revision(
    conn: &mut PgConnection,
    scope_id: &str,
    head: Option<Uuid>,
    revision: Revision,
) -> Result<(), StateError> {
    if let Some(id) = head {
        let previous: Json<Revision> = sqlx::query_scalar(
            "SELECT revision FROM terraform_protected_versions WHERE scope_id = $1 AND id = $2",
        )
        .bind(scope_id)
        .bind(id)
        .fetch_optional(conn)
        .await?
        .ok_or(StateError::Integrity)?;
        if !revision.advances(previous.0) {
            return Err(MutationError::Revision.into());
        }
    }
    Ok(())
}

async fn set_lock(
    conn: &mut PgConnection,
    scope_id: &str,
    lock: Option<Lock>,
) -> Result<(), StateError> {
    sqlx::query("UPDATE terraform_protected_scopes SET lock = $2 WHERE scope_id = $1")
        .bind(scope_id)
        .bind(lock.map(Json))
        .execute(conn)
        .await?;
    Ok(())
}

async fn publish_rows(
    conn: &mut PgConnection,
    scope_id: &str,
    version: &Version,
    epoch: i64,
    fingerprint: &[u8; 32],
) -> Result<(), StateError> {
    let updated = sqlx::query("WITH attempt AS (
        UPDATE terraform_protected_attempts SET status = 'committed'
        WHERE scope_id = $1 AND id = $2 AND epoch = $9 AND status = 'pending' AND expires_at > clock_timestamp() RETURNING id
    ), indexed AS (
        INSERT INTO terraform_protected_versions (scope_id, id, revision, created_at, version_id, ciphertext_sha256, ciphertext_bytes)
        SELECT $1, id, $3, $4, $5, $6, $7 FROM attempt RETURNING id
    ), receipted AS (
        INSERT INTO terraform_protected_receipts (scope_id, fingerprint, state_version_id, epoch)
        SELECT $1, $8, id, $9 FROM indexed
    ) UPDATE terraform_protected_scopes SET head_id = indexed.id FROM indexed WHERE scope_id = $1")
        .bind(scope_id).bind(version.id).bind(Json(version.revision)).bind(version.created_at)
        .bind(&version.blob.version_id).bind(version.blob.ciphertext_sha256.as_slice())
        .bind(i64::try_from(version.blob.ciphertext_bytes).map_err(|_| StateError::Integrity)?)
        .bind(fingerprint.as_slice()).bind(epoch).execute(conn).await?.rows_affected();
    if updated != 1 {
        return Err(StateError::Conflict);
    }
    Ok(())
}

async fn load_version(
    conn: &mut PgConnection,
    scope_id: &str,
    id: Uuid,
) -> Result<Version, StateError> {
    let (Json(revision), created_at, version_id, sha, len): (Json<Revision>, DateTime<Utc>, String, Vec<u8>, i64) = sqlx::query_as(
        "SELECT revision, created_at, version_id, ciphertext_sha256, ciphertext_bytes FROM terraform_protected_versions WHERE scope_id = $1 AND id = $2",
    ).bind(scope_id).bind(id).fetch_optional(conn).await?.ok_or(StateError::Integrity)?;
    Ok(Version {
        id,
        revision,
        created_at,
        blob: BlobRef {
            opaque_object_id: id,
            version_id,
            ciphertext_sha256: sha.try_into().map_err(|_| StateError::Integrity)?,
            ciphertext_bytes: len.try_into().map_err(|_| StateError::Integrity)?,
        },
    })
}

async fn receipt(
    conn: &mut PgConnection,
    scope_id: &str,
    fingerprint: &[u8; 32],
) -> Result<bool, StateError> {
    let status = sqlx::query_scalar::<_, bool>("SELECT COALESCE(s.head_id = r.state_version_id AND s.epoch = r.epoch AND s.status = 'reconciled', FALSE)
        FROM terraform_protected_receipts r JOIN terraform_protected_scopes s USING (scope_id)
        WHERE r.scope_id = $1 AND r.fingerprint = $2")
        .bind(scope_id).bind(fingerprint.as_slice()).fetch_optional(conn).await?;
    match status {
        None => Ok(false),
        Some(true) => Ok(true),
        Some(false) => Err(StateError::Conflict),
    }
}
