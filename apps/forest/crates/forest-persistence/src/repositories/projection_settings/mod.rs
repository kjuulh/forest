mod error;

pub use error::ChangeError;

use std::sync::Arc;

use anyhow::Context;
use async_trait::async_trait;
use chrono::Utc;
use forest_domain::{
    identity::Actor,
    releases::projection_settings::{
        self as rules, CATEGORY, Check, Invalid, STREAM, SettingsChanged, Snapshot, Values,
    },
};
use mire::{
    Event, EventStore, EventStoreError, EventTypeStatic, ExpectedVersion, ReadDirection,
    StreamQuery,
};
use sqlx::{Executor, PgConnection, Postgres};

const LOCK: i64 = 0x4652_4d50_524f_4a01;

#[async_trait]
pub trait ProjectionSettingsStore: Send + Sync {
    async fn load(&self) -> anyhow::Result<Snapshot>;

    async fn change(
        &self,
        expected_revision: i64,
        values: Values,
        reason: &str,
        actor: &Actor,
        request_id: Option<String>,
    ) -> Result<Snapshot, ChangeError>;
}

#[derive(Clone)]
pub struct ProjectionSettings(Arc<dyn ProjectionSettingsStore>);

impl ProjectionSettings {
    pub fn new(store: impl ProjectionSettingsStore + 'static) -> Self {
        Self(Arc::new(store))
    }

    pub async fn load(&self) -> anyhow::Result<Snapshot> {
        self.0.load().await
    }

    pub async fn change(
        &self,
        expected_revision: i64,
        values: Values,
        reason: &str,
        actor: &Actor,
        request_id: Option<String>,
    ) -> Result<Snapshot, ChangeError> {
        self.0
            .change(expected_revision, values, reason, actor, request_id)
            .await
    }
}

pub struct PgProjectionSettings(EventStore);

impl PgProjectionSettings {
    pub fn new(store: EventStore) -> Self {
        Self(store)
    }
}

/// Serialises settings writers, generation registration and the active-pointer update.
pub async fn lock(conn: &mut PgConnection) -> sqlx::Result<()> {
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(LOCK)
        .execute(conn)
        .await?;
    Ok(())
}

pub async fn load(store: &EventStore) -> anyhow::Result<Snapshot> {
    Ok(load_head(store.pool()).await?.0)
}

/// Call under `lock`, on the connection that then acts on what it read.
pub async fn load_locked(conn: &mut PgConnection) -> anyhow::Result<Snapshot> {
    Ok(load_head(conn).await?.0)
}

async fn load_head<'e>(
    executor: impl Executor<'e, Database = Postgres>,
) -> anyhow::Result<(Snapshot, i64)> {
    let mut tail = EventStore::read_stream_with(
        executor,
        STREAM,
        StreamQuery {
            direction: ReadDirection::Backward,
            from_version: 0,
            limit: 1,
        },
    )
    .await
    .context("read projection settings stream head")?;
    let Some(head) = tail.pop() else {
        return Ok((Snapshot::default(), 0));
    };
    anyhow::ensure!(
        head.event_type == SettingsChanged::EVENT_TYPE,
        "unexpected projection settings event at revision {}",
        head.stream_version
    );
    let event: SettingsChanged = serde_json::from_value(head.data).map_err(|_| {
        anyhow::anyhow!(
            "invalid projection settings event at revision {}",
            head.stream_version
        )
    })?;
    event.validate().map_err(|Invalid(rule)| {
        anyhow::anyhow!(
            "invalid projection settings at revision {}: {rule}",
            head.stream_version
        )
    })?;
    Ok((
        Snapshot {
            revision: head.stream_version,
            values: event.values,
        },
        event.highest_generation,
    ))
}

#[async_trait]
impl ProjectionSettingsStore for PgProjectionSettings {
    async fn load(&self) -> anyhow::Result<Snapshot> {
        load(&self.0).await
    }

    async fn change(
        &self,
        expected_revision: i64,
        values: Values,
        reason: &str,
        actor: &Actor,
        request_id: Option<String>,
    ) -> Result<Snapshot, ChangeError> {
        let reason = rules::reason(reason)?;

        let mut tx = self
            .0
            .pool()
            .begin()
            .await
            .context("begin projection settings change")?;
        lock(&mut tx).await.context("lock projection settings")?;
        let (current, mut highest_generation) = load_head(&mut *tx).await?;
        if current.revision != expected_revision {
            return Err(ChangeError::Conflict);
        }
        if current.values == values {
            tx.rollback()
                .await
                .context("end unchanged projection settings transaction")?;
            return Ok(current);
        }

        match rules::check(current.values, values)? {
            Check::Reserve(generation) => {
                let max_registered: Option<i64> = sqlx::query_scalar(
                    "SELECT generation FROM forest_release_projection_generation
                     ORDER BY generation DESC LIMIT 1",
                )
                .fetch_optional(&mut *tx)
                .await
                .context("read highest registered projection generation")?;
                highest_generation =
                    rules::reserve(generation, highest_generation, max_registered, values)?;
            }
            Check::Ready(generation) => {
                let ready: Option<i64> = sqlx::query_scalar(
                    "SELECT generation FROM forest_release_projection_generation
                     WHERE generation = $1 AND ready_at IS NOT NULL FOR SHARE",
                )
                .bind(generation)
                .fetch_optional(&mut *tx)
                .await
                .context("check selected projection generation readiness")?;
                if ready.is_none() {
                    return Err(ChangeError::NotReady);
                }
            }
            Check::None => {}
        }

        let expected = if current.revision == 0 {
            ExpectedVersion::NoStream
        } else {
            ExpectedVersion::Exact(current.revision)
        };
        let revision = EventStore::append_in_tx(
            &mut tx,
            STREAM,
            CATEGORY,
            expected,
            &[Event::new(SettingsChanged {
                values,
                highest_generation,
                reason: reason.into(),
                actor_id: actor.actor_id(),
                actor_type: actor.actor_type().into(),
                request_id,
                changed_at: Utc::now(),
            })],
        )
        .await
        .map_err(|err| match err {
            EventStoreError::ConcurrencyConflict { .. } => ChangeError::Conflict,
            err => {
                ChangeError::Store(anyhow::Error::new(err).context("append projection settings"))
            }
        })?;
        tx.commit()
            .await
            .context("commit projection settings change")?;
        Ok(Snapshot { revision, values })
    }
}

#[cfg(test)]
mod tests;
