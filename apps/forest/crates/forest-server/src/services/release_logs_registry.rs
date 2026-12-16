use std::{collections::HashMap, fmt::Display};

use anyhow::Context;
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use uuid::Uuid;

use crate::State;

#[derive(Clone)]
pub struct ReleaseLogsRegistry {
    db: PgPool,
}

impl ReleaseLogsRegistry {
    pub fn new(db: PgPool) -> Self {
        Self { db }
    }

    pub async fn insert_log_block(
        &self,
        attempt: Uuid,
        release_intent_id: Uuid,
        destination_id: Uuid,
        log_lines: &[LogLine],
        sequence: i64,
    ) -> anyhow::Result<()> {
        sqlx::query!(
            r#"
                INSERT INTO release_logs (
                    release_attempt,
                    release_intent_id,
                    destination_id,
                    log_lines,
                    sequence
                ) VALUES (
                    $1,
                    $2,
                    $3,
                    $4,
                    $5
                );
            "#,
            attempt,
            release_intent_id,
            destination_id,
            serde_json::to_value(log_lines).context("serialize log lines")?,
            sequence
        )
        .execute(&self.db)
        .await
        .context("insert log block")?;

        Ok(())
    }

    pub async fn get_logs_by_attempt(&self, attempt: Uuid) -> anyhow::Result<Vec<LogBlock>> {
        let records = sqlx::query!(
            r#"
                SELECT
                    id,
                    release_attempt,
                    release_intent_id,
                    destination_id,
                    log_lines,
                    sequence,
                    created
                FROM release_logs
                WHERE release_attempt = $1
                ORDER BY sequence ASC
            "#,
            attempt
        )
        .fetch_all(&self.db)
        .await
        .context("get logs by attempt")?;

        records
            .into_iter()
            .map(|r| {
                Ok(LogBlock {
                    id: r.id,
                    release_attempt: r.release_attempt,
                    release_intent_id: r.release_intent_id,
                    destination_id: r.destination_id,
                    log_lines: serde_json::from_value(r.log_lines).context("parse log lines")?,
                    sequence: r.sequence,
                    created: r.created,
                })
            })
            .collect()
    }

    pub async fn get_logs_by_intent(
        &self,
        release_intent_id: Uuid,
    ) -> anyhow::Result<Vec<LogBlock>> {
        let records = sqlx::query!(
            r#"
                SELECT
                    id,
                    release_attempt,
                    release_intent_id,
                    destination_id,
                    log_lines,
                    sequence,
                    created
                FROM release_logs
                WHERE release_intent_id = $1
                ORDER BY created ASC, sequence ASC
            "#,
            release_intent_id
        )
        .fetch_all(&self.db)
        .await
        .context("get logs by release intent")?;

        records
            .into_iter()
            .map(|r| {
                Ok(LogBlock {
                    id: r.id,
                    release_attempt: r.release_attempt,
                    release_intent_id: r.release_intent_id,
                    destination_id: r.destination_id,
                    log_lines: serde_json::from_value(r.log_lines).context("parse log lines")?,
                    sequence: r.sequence,
                    created: r.created,
                })
            })
            .collect()
    }

    /// Each writer numbers its own blocks from zero, so `seen` holds the last sequence read per
    /// attempt. Blocks come back in the order they were written.
    pub async fn get_unseen_logs(
        &self,
        release_intent_id: Uuid,
        destination_id: Uuid,
        seen: &HashMap<Uuid, i64>,
    ) -> anyhow::Result<Vec<LogBlock>> {
        let (attempts, sequences): (Vec<Uuid>, Vec<i64>) = seen
            .iter()
            .map(|(attempt, sequence)| (*attempt, *sequence))
            .unzip();
        let records = sqlx::query!(
            r#"
                SELECT
                    id,
                    release_attempt,
                    release_intent_id,
                    destination_id,
                    log_lines,
                    sequence,
                    created
                FROM release_logs
                WHERE release_intent_id = $1
                  AND destination_id = $2
                  AND NOT EXISTS (
                      SELECT 1
                      FROM unnest($3::uuid[], $4::bigint[]) AS seen(attempt, sequence)
                      WHERE seen.attempt = release_logs.release_attempt
                        AND release_logs.sequence <= seen.sequence
                  )
                ORDER BY created ASC, sequence ASC
            "#,
            release_intent_id,
            destination_id,
            &attempts,
            &sequences
        )
        .fetch_all(&self.db)
        .await
        .context("get unseen logs")?;

        records
            .into_iter()
            .map(|r| {
                Ok(LogBlock {
                    id: r.id,
                    release_attempt: r.release_attempt,
                    release_intent_id: r.release_intent_id,
                    destination_id: r.destination_id,
                    log_lines: serde_json::from_value(r.log_lines).context("parse log lines")?,
                    sequence: r.sequence,
                    created: r.created,
                })
            })
            .collect()
    }
}

pub trait ReleaseLogsRegistryState {
    fn release_logs_registry(&self) -> ReleaseLogsRegistry;
}

impl ReleaseLogsRegistryState for State {
    fn release_logs_registry(&self) -> ReleaseLogsRegistry {
        ReleaseLogsRegistry::new(self.db.clone())
    }
}

#[derive(Debug, Clone)]
pub struct LogBlock {
    pub id: Uuid,
    pub release_attempt: Uuid,
    pub release_intent_id: Uuid,
    pub destination_id: Uuid,
    pub log_lines: Vec<LogLine>,
    pub sequence: i64,
    pub created: chrono::DateTime<chrono::Utc>,
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct LogLine {
    pub channel: LogChannel,
    pub line: String,
    pub timestamp: u128,
    // Legacy producers relied on value hiding during replay.
    #[serde(default)]
    pub(crate) native: bool,
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogChannel {
    #[serde(rename = "stdout")]
    Stdout,
    #[serde(rename = "stderr")]
    Stderr,
}

impl Display for LogChannel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LogChannel::Stdout => f.write_str("stdout"),
            LogChannel::Stderr => f.write_str("stderr"),
        }
    }
}

impl LogChannel {
    pub fn size(&self) -> usize {
        match self {
            LogChannel::Stdout => 6,
            LogChannel::Stderr => 6,
        }
    }
}
