use std::time::Duration;

use chrono::{DateTime, Utc};
use forage_core::integrations::IntegrationError;
use forage_core::integrations::event_sink::IntegrationEventRecord;
use forage_core::integrations::event_sink::delivery::{
    ClaimedDelivery, EventDelivery, EventDeliveryStatus, EventDeliveryStore, command_error,
    enqueue_command,
};
use forage_core::integrations::event_sink::delivery_domain::{
    AttemptResult, DeliveryCommand, DeliveryCommandError, DeliveryState, delivery_id,
    test_delivery_id,
};
use mire::{Command, EventStore, EventStoreError, TransactionScope};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

pub struct PgEventDeliveryStore {
    pool: PgPool,
    events: EventStore,
}

impl PgEventDeliveryStore {
    pub fn new(pool: PgPool, events: EventStore) -> Self {
        Self { pool, events }
    }
}

fn store_err(e: impl std::fmt::Display) -> IntegrationError {
    IntegrationError::Store(e.to_string())
}

fn event_store_err(e: EventStoreError) -> IntegrationError {
    match e {
        EventStoreError::ConcurrencyConflict { .. } => {
            IntegrationError::Store("the delivery changed concurrently; retry".into())
        }
        e => store_err(e),
    }
}

fn parse_id(id: &str) -> Result<Uuid, IntegrationError> {
    Uuid::parse_str(id).map_err(|_| IntegrationError::NotFound(id.to_string()))
}

#[derive(sqlx::FromRow)]
struct Row {
    id: Uuid,
    integration_id: Uuid,
    organisation: String,
    event_id: String,
    event_type: String,
    event_payload: serde_json::Value,
    status: String,
    attempts: i32,
    next_attempt_at: DateTime<Utc>,
    first_attempt_at: Option<DateTime<Utc>>,
    last_status_code: Option<i32>,
    last_error: Option<String>,
    is_test: bool,
    created_at: DateTime<Utc>,
    delivered_at: Option<DateTime<Utc>>,
}

#[derive(sqlx::FromRow)]
struct ClaimRow {
    #[sqlx(flatten)]
    row: Row,
    claims: i32,
    lease_token: Uuid,
}

impl Row {
    fn into_delivery(self) -> Result<EventDelivery, IntegrationError> {
        Ok(EventDelivery {
            id: self.id.to_string(),
            integration_id: self.integration_id.to_string(),
            organisation: self.organisation,
            event_id: self.event_id,
            event_type: self.event_type,
            event_payload: self.event_payload,
            status: EventDeliveryStatus::parse(&self.status)
                .ok_or_else(|| store_err(format!("unknown status {}", self.status)))?,
            attempts: self.attempts,
            next_attempt_at: self.next_attempt_at,
            first_attempt_at: self.first_attempt_at,
            last_status_code: self.last_status_code,
            last_error: self.last_error,
            is_test: self.is_test,
            created_at: self.created_at,
            delivered_at: self.delivered_at,
        })
    }
}

/// The read model is a function of the aggregate state, upserted at the
/// stream version that produced it so an older state never wins. Queue
/// columns are left to the claim and outcome paths. Writers lock the read
/// model row before the stream, in that order, so they cannot deadlock.
pub async fn project(
    state: &DeliveryState,
    stream_version: i64,
    conn: &mut PgConnection,
) -> Result<(), IntegrationError> {
    let delivery = EventDelivery::from_state(state)
        .ok_or_else(|| store_err("projected a delivery that does not exist"))?;
    sqlx::query(
        "INSERT INTO event_deliveries
            (organisation, id, integration_id, event_id, event_type, event_payload, status,
             attempts, next_attempt_at, first_attempt_at, last_status_code, last_error,
             is_test, created_at, updated_at, delivered_at, stream_version)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17)
         ON CONFLICT (id) DO UPDATE SET
            status = EXCLUDED.status, attempts = EXCLUDED.attempts,
            next_attempt_at = EXCLUDED.next_attempt_at, first_attempt_at = EXCLUDED.first_attempt_at,
            last_status_code = EXCLUDED.last_status_code, last_error = EXCLUDED.last_error,
            updated_at = EXCLUDED.updated_at, delivered_at = EXCLUDED.delivered_at,
            stream_version = EXCLUDED.stream_version
         WHERE event_deliveries.stream_version < EXCLUDED.stream_version",
    )
    .bind(&delivery.organisation)
    .bind(parse_id(&delivery.id)?)
    .bind(parse_id(&delivery.integration_id)?)
    .bind(&delivery.event_id)
    .bind(&delivery.event_type)
    .bind(&delivery.event_payload)
    .bind(delivery.status.as_str())
    .bind(delivery.attempts)
    .bind(delivery.next_attempt_at)
    .bind(delivery.first_attempt_at)
    .bind(delivery.last_status_code)
    .bind(&delivery.last_error)
    .bind(delivery.is_test)
    .bind(delivery.created_at)
    .bind(state.updated_at.unwrap_or(delivery.created_at))
    .bind(delivery.delivered_at)
    .bind(stream_version)
    .execute(conn)
    .await
    .map_err(store_err)?;
    Ok(())
}

/// One decision on one delivery inside the caller's unit of work: load under
/// the stream lock, decide (pure), save the events and project the result.
/// Returns false when the command was already satisfied and recorded nothing.
async fn decide(
    scope: &mut TransactionScope<'_>,
    stream_id: &str,
    command: DeliveryCommand,
) -> Result<bool, Decided> {
    let mut root = scope
        .load_or_default_for_update::<DeliveryState>(stream_id)
        .await
        .map_err(|e| Decided::Store(event_store_err(e)))?;
    let events = command.handle(&root.state).map_err(Decided::Rejected)?;
    if events.is_empty() {
        return Ok(false);
    }
    root.record_many(events);
    scope
        .save(&mut root)
        .await
        .map_err(|e| Decided::Store(event_store_err(e)))?;
    project(&root.state, root.version, scope.tx())
        .await
        .map_err(Decided::Store)?;
    Ok(true)
}

enum Decided {
    Rejected(DeliveryCommandError),
    Store(IntegrationError),
}

impl Decided {
    fn into_error(self, id: &str) -> IntegrationError {
        match self {
            Decided::Rejected(e) => command_error(e, id),
            Decided::Store(e) => e,
        }
    }
}

const COLUMNS: &str = "id, integration_id, organisation, event_id, event_type, event_payload, status, \
     attempts, next_attempt_at, first_attempt_at, last_status_code, last_error, is_test, \
     created_at, delivered_at";

#[async_trait::async_trait]
impl EventDeliveryStore for PgEventDeliveryStore {
    async fn enqueue(
        &self,
        event: &IntegrationEventRecord,
        integration_ids: &[String],
    ) -> Result<usize, IntegrationError> {
        let mut scope = self
            .events
            .begin_transaction()
            .await
            .map_err(event_store_err)?;
        let at = Utc::now();
        let mut inserted = 0;
        for integration_id in integration_ids {
            let id = delivery_id(integration_id, &event.id);
            let command = enqueue_command(id.clone(), integration_id, event, false, at);
            if decide(&mut scope, &id, command)
                .await
                .map_err(|e| e.into_error(&id))?
            {
                inserted += 1;
            }
        }
        scope.commit().await.map_err(event_store_err)?;
        Ok(inserted)
    }

    async fn enqueue_test(
        &self,
        integration_id: &str,
        event: &IntegrationEventRecord,
    ) -> Result<String, IntegrationError> {
        let id = test_delivery_id();
        let mut scope = self
            .events
            .begin_transaction()
            .await
            .map_err(event_store_err)?;
        let command = enqueue_command(id.clone(), integration_id, event, true, Utc::now());
        decide(&mut scope, &id, command)
            .await
            .map_err(|e| e.into_error(&id))?;
        scope.commit().await.map_err(event_store_err)?;
        Ok(id)
    }

    async fn claim_due(
        &self,
        limit: usize,
        lease: Duration,
    ) -> Result<Vec<ClaimedDelivery>, IntegrationError> {
        let rows: Vec<ClaimRow> = sqlx::query_as(
            "WITH due AS (
                SELECT id FROM event_deliveries
                WHERE status IN ('pending', 'retrying')
                  AND next_attempt_at <= clock_timestamp()
                  AND (leased_until IS NULL OR leased_until < clock_timestamp())
                ORDER BY next_attempt_at
                LIMIT $1
                FOR UPDATE SKIP LOCKED
             )
             UPDATE event_deliveries d SET
                claims = d.claims + 1,
                lease_token = gen_random_uuid(),
                leased_until = clock_timestamp() + make_interval(secs => $2)
             FROM due WHERE d.id = due.id
             RETURNING d.id, d.integration_id, d.organisation, d.event_id, d.event_type,
                d.event_payload, d.status, d.attempts, d.next_attempt_at, d.first_attempt_at,
                d.last_status_code, d.last_error, d.is_test, d.created_at, d.delivered_at,
                d.claims, d.lease_token",
        )
        .bind(limit as i64)
        .bind(lease.as_secs_f64())
        .fetch_all(&self.pool)
        .await
        .map_err(store_err)?;
        rows.into_iter()
            .map(|r| {
                Ok(ClaimedDelivery {
                    lease_token: r.lease_token.to_string(),
                    attempt: r.claims,
                    delivery: r.row.into_delivery()?,
                })
            })
            .collect()
    }

    async fn record_attempt(
        &self,
        claim: &ClaimedDelivery,
        result: AttemptResult,
        at: DateTime<Utc>,
    ) -> Result<bool, IntegrationError> {
        let id = parse_id(&claim.delivery.id)?;
        let token = parse_id(&claim.lease_token)?;
        let mut scope = self
            .events
            .begin_transaction()
            .await
            .map_err(event_store_err)?;

        let holder: Option<Option<Uuid>> =
            sqlx::query_scalar("SELECT lease_token FROM event_deliveries WHERE id = $1 FOR UPDATE")
                .bind(id)
                .fetch_optional(&mut **scope.tx())
                .await
                .map_err(store_err)?;
        if holder.flatten() != Some(token) {
            scope.rollback().await.map_err(event_store_err)?;
            return Ok(false);
        }

        let command = DeliveryCommand::RecordAttempt {
            attempt: claim.attempt,
            result,
            at,
        };
        match decide(&mut scope, &claim.delivery.id, command).await {
            Ok(_) => {}
            Err(Decided::Rejected(
                DeliveryCommandError::StaleAttempt { .. } | DeliveryCommandError::NotDue,
            )) => {
                scope.rollback().await.map_err(event_store_err)?;
                return Ok(false);
            }
            Err(e) => return Err(e.into_error(&claim.delivery.id)),
        }

        sqlx::query(
            "UPDATE event_deliveries SET lease_token = NULL, leased_until = NULL WHERE id = $1",
        )
        .bind(id)
        .execute(&mut **scope.tx())
        .await
        .map_err(store_err)?;
        scope.commit().await.map_err(event_store_err)?;
        Ok(true)
    }

    async fn list_deliveries(
        &self,
        integration_id: &str,
        limit: usize,
    ) -> Result<Vec<EventDelivery>, IntegrationError> {
        let rows: Vec<Row> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "SELECT {COLUMNS} FROM event_deliveries
             WHERE integration_id = $1 ORDER BY created_at DESC LIMIT $2"
        )))
        .bind(parse_id(integration_id)?)
        .bind(limit as i64)
        .fetch_all(&self.pool)
        .await
        .map_err(store_err)?;
        rows.into_iter().map(Row::into_delivery).collect()
    }

    async fn resend(
        &self,
        integration_id: &str,
        id: &str,
        by: &str,
    ) -> Result<(), IntegrationError> {
        let row_id = parse_id(id)?;
        let mut scope = self
            .events
            .begin_transaction()
            .await
            .map_err(event_store_err)?;
        let owner: Option<Uuid> = sqlx::query_scalar(
            "SELECT integration_id FROM event_deliveries WHERE id = $1 FOR UPDATE",
        )
        .bind(row_id)
        .fetch_optional(&mut **scope.tx())
        .await
        .map_err(store_err)?;
        if owner != Some(parse_id(integration_id)?) {
            scope.rollback().await.map_err(event_store_err)?;
            return Err(IntegrationError::NotFound(id.to_string()));
        }

        let command = DeliveryCommand::RequestResend {
            by: by.to_string(),
            at: Utc::now(),
        };
        decide(&mut scope, id, command)
            .await
            .map_err(|e| e.into_error(id))?;
        sqlx::query(
            "UPDATE event_deliveries SET claims = 0, lease_token = NULL, leased_until = NULL WHERE id = $1",
        )
        .bind(row_id)
        .execute(&mut **scope.tx())
        .await
        .map_err(store_err)?;
        scope.commit().await.map_err(event_store_err)?;
        Ok(())
    }

    async fn prune_terminal(&self, older_than: Duration) -> Result<usize, IntegrationError> {
        let result = sqlx::query(
            "DELETE FROM event_deliveries
             WHERE status IN ('delivered', 'failed', 'skipped')
               AND updated_at < clock_timestamp() - make_interval(secs => $1)",
        )
        .bind(older_than.as_secs_f64())
        .execute(&self.pool)
        .await
        .map_err(store_err)?;
        Ok(result.rows_affected() as usize)
    }
}
