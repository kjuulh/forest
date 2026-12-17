use anyhow::Context;
use async_trait::async_trait;
use forest_domain::destinations::{CreateDestinationParams, Destination, DestinationType};
use sqlx::{PgPool, Row};
use uuid::Uuid;

use super::{DestinationRecord, DestinationsReadModel};

pub struct PgDestinations(PgPool);

impl PgDestinations {
    pub fn new(pool: PgPool) -> Self {
        Self(pool)
    }
}

#[async_trait]
impl DestinationsReadModel for PgDestinations {
    async fn environment_id(&self, organisation: &str, environment: &str) -> anyhow::Result<Uuid> {
        let env_row =
            sqlx::query("SELECT id FROM environments WHERE organisation = $1 AND name = $2")
                .bind(organisation)
                .bind(environment)
                .fetch_optional(&self.0)
                .await
                .context("lookup environment")?
                .context("environment not found for this organisation")?;
        Ok(env_row.get("id"))
    }

    async fn lookup_seed(
        &self,
        organisation: &str,
        name: &str,
    ) -> anyhow::Result<Option<(Uuid, CreateDestinationParams)>> {
        let rec = sqlx::query!(
            "
                SELECT id, environment, environment_id, metadata, sensitive_keys,
                       type_organisation, type_name, type_version
                FROM destinations
                WHERE organisation = $1 AND name = $2
                LIMIT 1;
            ",
            organisation,
            name
        )
        .fetch_optional(&self.0)
        .await
        .context("look up destination projection")?;

        let Some(rec) = rec else { return Ok(None) };

        Ok(Some((
            rec.id,
            CreateDestinationParams {
                organisation: organisation.to_string(),
                name: name.to_string(),
                environment: rec.environment,
                environment_id: rec.environment_id,
                metadata: serde_json::from_value(rec.metadata).context("metadata is invalid")?,
                sensitive_keys: serde_json::from_value(rec.sensitive_keys)
                    .context("sensitive_keys is invalid")?,
                type_organisation: rec.type_organisation,
                type_name: rec.type_name,
                type_version: rec.type_version as u32,
            },
        )))
    }

    async fn get(&self, destination_id: &Uuid) -> anyhow::Result<Option<Destination>> {
        let rec = sqlx::query!(
            "
                SELECT
                    organisation,
                    name,
                    metadata,
                    sensitive_keys,
                    environment,
                    type_organisation,
                    type_name,
                    type_version
                FROM destinations
                WHERE id = $1
                LIMIT 1;
            ",
            destination_id
        )
        .fetch_optional(&self.0)
        .await
        .context("get destination")?;

        let Some(rec) = rec else { return Ok(None) };

        Ok(Some(
            Destination::new(
                &rec.organisation,
                &rec.name,
                &rec.environment,
                serde_json::from_value(rec.metadata).context("metadata is invalid")?,
                DestinationType {
                    organisation: rec.type_organisation,
                    name: rec.type_name,
                    version: rec.type_version as usize,
                    description: String::new(),
                    fields: vec![],
                },
            )
            .with_sensitive_keys(
                serde_json::from_value(rec.sensitive_keys).context("sensitive_keys is invalid")?,
            ),
        ))
    }

    async fn get_by_name(
        &self,
        organisation: &str,
        name: &str,
    ) -> anyhow::Result<Option<DestinationRecord>> {
        let row = sqlx::query(
            "SELECT id, organisation, name, metadata, sensitive_keys, environment,
                    environment_id, type_organisation, type_name, type_version
             FROM destinations
             WHERE organisation = $1 AND name = $2
             LIMIT 1",
        )
        .bind(organisation)
        .bind(name)
        .fetch_optional(&self.0)
        .await
        .context("get destination by name")?;

        let Some(row) = row else { return Ok(None) };

        Ok(Some(DestinationRecord::from_row(row)?))
    }

    async fn list(&self, organisation: &str) -> anyhow::Result<Vec<Destination>> {
        let recs = sqlx::query!(
            "
                SELECT
                    id,
                    organisation,
                    name,
                    metadata,
                    sensitive_keys,
                    environment,
                    type_organisation,
                    type_name,
                    type_version
                FROM destinations
                WHERE organisation = $1
            ",
            organisation,
        )
        .fetch_all(&self.0)
        .await
        .context("get destinations (db)")?;

        recs.into_iter()
            .map(|r| {
                Ok(Destination::new(
                    &r.organisation,
                    &r.name,
                    &r.environment,
                    serde_json::from_value(r.metadata).context("parse metadata")?,
                    DestinationType {
                        organisation: r.type_organisation,
                        name: r.type_name,
                        version: r.type_version as usize,
                        description: String::new(),
                        fields: vec![],
                    },
                )
                .with_sensitive_keys(
                    serde_json::from_value(r.sensitive_keys).context("parse sensitive_keys")?,
                ))
            })
            .collect::<anyhow::Result<Vec<_>>>()
    }
}
