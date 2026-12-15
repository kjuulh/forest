use anyhow::Context;
use mire::{Aggregate, HandledEvent, TransactionalEventHandler};
use sqlx::PgConnection;
use uuid::Uuid;

use forest_domain::policies::aggregate::{PolicyAggregate, PolicyEvent};

/// The legacy `policies` rows have no stream-version guard, so this projection is inline only.
pub struct PolicyRows;

impl TransactionalEventHandler for PolicyRows {
    type Aggregate = PolicyAggregate;

    async fn handle(
        &self,
        event: HandledEvent<PolicyEvent>,
        conn: &mut PgConnection,
    ) -> anyhow::Result<()> {
        match &event.event {
            PolicyEvent::Created {
                policy_id,
                project_id,
                name,
                policy_type,
                config,
            } => {
                sqlx::query(
                    "INSERT INTO policies (id, project_id, name, policy_type, config)
                     VALUES ($1, $2, $3, $4, $5)",
                )
                .bind(policy_id)
                .bind(project_id)
                .bind(name)
                .bind(policy_type)
                .bind(config)
                .execute(conn)
                .await
                .context("insert policy projection")?;
            }
            PolicyEvent::ConfigUpdated {
                policy_type,
                config,
            } => {
                let (project_id, name) = stream_parts(event.stream_id())?;
                let result = sqlx::query(
                    "UPDATE policies SET policy_type = $3, config = $4, updated_at = now()
                     WHERE project_id = $1 AND name = $2",
                )
                .bind(project_id)
                .bind(name)
                .bind(policy_type)
                .bind(config)
                .execute(conn)
                .await
                .context("update policy projection")?;
                anyhow::ensure!(result.rows_affected() == 1, "policy not found after update");
            }
            PolicyEvent::EnabledToggled { enabled } => {
                let (project_id, name) = stream_parts(event.stream_id())?;
                let result = sqlx::query(
                    "UPDATE policies SET enabled = $3, updated_at = now()
                     WHERE project_id = $1 AND name = $2",
                )
                .bind(project_id)
                .bind(name)
                .bind(enabled)
                .execute(conn)
                .await
                .context("update policy projection")?;
                anyhow::ensure!(result.rows_affected() == 1, "policy not found after update");
            }
            PolicyEvent::Deleted => {
                let (project_id, name) = stream_parts(event.stream_id())?;
                let result =
                    sqlx::query("DELETE FROM policies WHERE project_id = $1 AND name = $2")
                        .bind(project_id)
                        .bind(name)
                        .execute(conn)
                        .await
                        .context("delete policy projection")?;
                anyhow::ensure!(
                    result.rows_affected() == 1,
                    "policy projection not found for delete"
                );
            }
        }
        Ok(())
    }
}

fn stream_parts(stream_id: &str) -> anyhow::Result<(Uuid, &str)> {
    let (project_id, name) = stream_id
        .strip_prefix(PolicyAggregate::stream_category())
        .and_then(|id| id.strip_prefix('-'))
        .and_then(|id| id.split_once('/'))
        .with_context(|| format!("{stream_id} does not name a project and policy"))?;
    Ok((
        Uuid::parse_str(project_id)
            .with_context(|| format!("{stream_id} does not name a project id"))?,
        name,
    ))
}
