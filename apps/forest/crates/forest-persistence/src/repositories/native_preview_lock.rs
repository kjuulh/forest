use sqlx::PgPool;
use uuid::Uuid;

pub struct Recovery<'a> {
    pub state_id: &'a str,
    pub organisation: &'a str,
    pub organisation_id: Uuid,
    pub project: &'a str,
    pub environment: &'a str,
    pub destination: &'a str,
    pub user_id: Uuid,
    pub intent: Uuid,
    pub lock_id: &'a str,
    pub head_version: i64,
}

pub enum Refusal {
    Admin,
    Owner,
    Head,
}

impl Recovery<'_> {
    /// A recovery and its audit event commit together, or neither does.
    pub async fn release(&self, db: &PgPool) -> anyhow::Result<Result<(), Refusal>> {
        let mut tx = db.begin().await?;
        sqlx::query("SELECT set_config('lock_timeout', '2s', true), set_config('statement_timeout', '5s', true)")
            .execute(&mut *tx)
            .await?;

        // Serialize the mutation with demotion or revocation of this human grant.
        let admin = sqlx::query_scalar::<_, i32>(
            "SELECT 1 FROM organisation_members
             WHERE organisation_id = $1 AND user_id = $2 AND role = 'admin' FOR SHARE",
        )
        .bind(self.organisation_id)
        .bind(self.user_id)
        .fetch_optional(&mut *tx)
        .await?;
        if admin.is_none() {
            return Ok(Err(Refusal::Admin));
        }

        let legacy = sqlx::query_scalar::<_, bool>("SELECT terraform_legacy_locator_available($1)")
            .bind(self.state_id)
            .fetch_one(&mut *tx)
            .await?;
        if !legacy {
            return Ok(Err(Refusal::Owner));
        }

        let owner = sqlx::query_scalar::<_, String>(
            "SELECT l.principal FROM terraform_state_locks l
             JOIN terraform_state_bindings b ON b.state_id = l.state_id
             JOIN release_states r ON r.release_id = l.release_id
             JOIN release_intents i ON i.id = r.release_intent_id
                 AND i.project_id = r.project_id AND i.artifact = r.artifact_id
             JOIN destinations d ON d.id = r.destination_id
                 AND d.organisation = b.organisation AND d.name = b.destination
             JOIN release_jobs j ON j.release_state_id = r.release_id
                 AND j.destination_id = r.destination_id AND j.organisation = b.organisation
             WHERE l.state_id = $1 AND b.organisation = $2 AND b.destination = $3
               AND l.lock_id = $4 AND i.id = $5 AND l.operation = 'native-preview'
               AND l.state_id = d.environment || '.' || r.project_id::text
               AND d.type_organisation = 'forest' AND d.type_name = 'terraform' AND d.type_version = 1
               AND i.status IN ('SUCCEEDED', 'FAILED', 'CANCELLED', 'TIMED_OUT', 'SUPERSEDED')
               AND r.status IN ('SUCCEEDED', 'FAILED', 'CANCELLED', 'TIMED_OUT', 'SUPERSEDED')
               AND r.mode = 'plan' AND i.stages->r.stage_id->>'native_intake' <> ''
               AND j.kind = 'plan' AND j.attempt = 1
               AND j.state IN ('succeeded', 'failed', 'interrupted')
               AND l.principal = 'job:' || j.id || '@' || j.fence::text
             FOR UPDATE OF l FOR SHARE OF b, d",
        )
        .bind(self.state_id)
        .bind(self.organisation)
        .bind(self.destination)
        .bind(self.lock_id)
        .bind(self.intent)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(owner) = owner else {
            return Ok(Err(Refusal::Owner));
        };

        // Read the head after taking the lock row. State writers need a share lock on that
        // row and cannot use a native-preview lock, so none can change the head before commit.
        let audited = sqlx::query(
            "WITH removed AS (
                DELETE FROM terraform_state_locks WHERE state_id = $1
                AND $2 = (SELECT id FROM terraform_states WHERE state_id = $1 ORDER BY id DESC LIMIT 1)
                RETURNING lock_id
             )
             INSERT INTO org_events (organisation, project, resource_type, action, resource_id, metadata)
             SELECT $3, $4, 'terraform_state', 'native_preview_lock_released', $1,
                 jsonb_build_object('actor', 'user:' || $5::uuid::text, 'environment', $6::text,
                     'destination', $7::text, 'release_intent_id', $8::text,
                     'lock_id', removed.lock_id, 'owner', $9::text, 'head_version', $2::bigint::text)
             FROM removed",
        )
        .bind(self.state_id)
        .bind(self.head_version)
        .bind(self.organisation)
        .bind(self.project)
        .bind(self.user_id)
        .bind(self.environment)
        .bind(self.destination)
        .bind(self.intent.to_string())
        .bind(owner)
        .execute(&mut *tx)
        .await?;
        if audited.rows_affected() != 1 {
            return Ok(Err(Refusal::Head));
        }
        tx.commit().await?;
        Ok(Ok(()))
    }
}
