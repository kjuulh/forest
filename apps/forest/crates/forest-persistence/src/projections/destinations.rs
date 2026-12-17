use anyhow::{Context, ensure};
use forest_domain::destinations::{DestinationAggregate, DestinationEvent};
use mire::{HandledEvent, TransactionalEventHandler};
use sqlx::PgConnection;

/// Destination rows have no stream-version guard, so this projection stays inline.
pub enum DestinationRows {
    // Create projected the submitted keys; the event stores the normalised keys.
    Create { sensitive_keys: Vec<String> },
    ByName { organisation: String, name: String },
    Seed,
}

impl DestinationRows {
    pub fn by_name(organisation: &str, name: &str) -> Self {
        Self::ByName {
            organisation: organisation.into(),
            name: name.into(),
        }
    }

    async fn apply(&self, event: DestinationEvent, conn: &mut PgConnection) -> anyhow::Result<()> {
        match (self, event) {
            (
                Self::Create { sensitive_keys },
                DestinationEvent::Created {
                    destination_id,
                    organisation,
                    name,
                    environment,
                    environment_id,
                    metadata,
                    type_organisation,
                    type_name,
                    type_version,
                    ..
                },
            ) => {
                sqlx::query(
                    "INSERT INTO destinations (
                            id, organisation, name, environment, environment_id,
                            metadata, sensitive_keys, type_organisation, type_name,
                            type_version
                        ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)",
                )
                .bind(destination_id)
                .bind(organisation)
                .bind(name)
                .bind(environment)
                .bind(environment_id)
                .bind(serde_json::to_value(metadata).unwrap())
                .bind(serde_json::to_value(sensitive_keys).unwrap())
                .bind(type_organisation)
                .bind(type_name)
                .bind(type_version as i32)
                .execute(conn)
                .await
                .context("insert destination projection")?;
                Ok(())
            }
            (Self::ByName { organisation, name }, event) => {
                Self::apply_change(organisation, name, event, conn).await
            }
            // Seeding an old stream records a row that already exists.
            (Self::Seed, DestinationEvent::Created { .. }) => Ok(()),
            _ => unreachable!("creation must project the submitted sensitive keys"),
        }
    }

    async fn apply_change(
        organisation: &str,
        name: &str,
        event: DestinationEvent,
        conn: &mut PgConnection,
    ) -> anyhow::Result<()> {
        let count = match event {
            DestinationEvent::MetadataUpdated { metadata } => sqlx::query(
                "UPDATE destinations SET metadata = $1
                         WHERE organisation = $2 AND name = $3",
            )
            .bind(serde_json::to_value(metadata).unwrap())
            .bind(organisation)
            .bind(name)
            .execute(conn)
            .await
            .context("update destination projection")?,
            DestinationEvent::SensitiveKeysUpdated { sensitive_keys } => sqlx::query(
                "UPDATE destinations SET sensitive_keys = $1
                         WHERE organisation = $2 AND name = $3",
            )
            .bind(serde_json::to_value(sensitive_keys).unwrap())
            .bind(organisation)
            .bind(name)
            .execute(conn)
            .await
            .context("update destination sensitive keys projection")?,
            DestinationEvent::Deleted => {
                let deleted = sqlx::query(
                    "DELETE FROM destinations
                         WHERE organisation = $1 AND name = $2",
                )
                .bind(organisation)
                .bind(name)
                .execute(conn)
                .await
                .context("delete destination projection")?;
                ensure!(
                    deleted.rows_affected() == 1,
                    "destination projection not found for delete"
                );
                return Ok(());
            }
            DestinationEvent::Created { .. } => {
                unreachable!("a by-name mutation cannot create a projection")
            }
        };
        ensure!(
            count.rows_affected() == 1,
            "destination projection not found for update"
        );
        Ok(())
    }
}

impl TransactionalEventHandler for DestinationRows {
    type Aggregate = DestinationAggregate;

    async fn handle(
        &self,
        event: HandledEvent<DestinationEvent>,
        conn: &mut PgConnection,
    ) -> anyhow::Result<()> {
        self.apply(event.event, conn).await
    }
}
