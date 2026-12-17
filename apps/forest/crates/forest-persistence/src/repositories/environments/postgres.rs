use anyhow::Context;
use async_trait::async_trait;
use sqlx::PgPool;
use uuid::Uuid;

use super::{EnvironmentRecord, EnvironmentRepository, EnvironmentsError};

pub struct PgEnvironments(PgPool);

impl PgEnvironments {
    pub fn new(db: PgPool) -> Self {
        Self(db)
    }
}

#[async_trait]
impl EnvironmentRepository for PgEnvironments {
    async fn create(
        &self,
        organisation: &str,
        name: &str,
        description: Option<&str>,
        sort_order: i32,
    ) -> Result<EnvironmentRecord, EnvironmentsError> {
        Ok(sqlx::query_as!(
            EnvironmentRecord,
            r#"
            INSERT INTO environments (organisation, name, description, sort_order)
            VALUES ($1, $2, $3, $4)
            RETURNING id, organisation, name, description, sort_order, created_at
            "#,
            organisation,
            name,
            description,
            sort_order,
        )
        .fetch_one(&self.0)
        .await
        .context("create environment")?)
    }

    async fn get_by_id(&self, id: &Uuid) -> Result<Option<EnvironmentRecord>, EnvironmentsError> {
        Ok(sqlx::query_as!(
            EnvironmentRecord,
            r#"
            SELECT id, organisation, name, description, sort_order, created_at
            FROM environments
            WHERE id = $1
            "#,
            id,
        )
        .fetch_optional(&self.0)
        .await
        .context("get environment by id")?)
    }

    async fn get_by_org_name(
        &self,
        organisation: &str,
        name: &str,
    ) -> Result<Option<EnvironmentRecord>, EnvironmentsError> {
        Ok(sqlx::query_as!(
            EnvironmentRecord,
            r#"
            SELECT id, organisation, name, description, sort_order, created_at
            FROM environments
            WHERE organisation = $1 AND name = $2
            "#,
            organisation,
            name,
        )
        .fetch_optional(&self.0)
        .await
        .context("get environment by org+name")?)
    }

    async fn list(&self, organisation: &str) -> Result<Vec<EnvironmentRecord>, EnvironmentsError> {
        Ok(sqlx::query_as!(
            EnvironmentRecord,
            r#"
            SELECT id, organisation, name, description, sort_order, created_at
            FROM environments
            WHERE organisation = $1
            ORDER BY sort_order, name
            "#,
            organisation,
        )
        .fetch_all(&self.0)
        .await
        .context("list environments")?)
    }

    async fn update(
        &self,
        id: &Uuid,
        description: Option<&str>,
        sort_order: Option<i32>,
    ) -> Result<EnvironmentRecord, EnvironmentsError> {
        Ok(sqlx::query_as!(
            EnvironmentRecord,
            r#"
            UPDATE environments
            SET
                description = COALESCE($2, description),
                sort_order = COALESCE($3, sort_order),
                updated_at = now()
            WHERE id = $1
            RETURNING id, organisation, name, description, sort_order, created_at
            "#,
            id,
            description,
            sort_order,
        )
        .fetch_one(&self.0)
        .await
        .context("update environment")?)
    }

    async fn delete(&self, id: &Uuid) -> Result<(), EnvironmentsError> {
        let res = sqlx::query!("DELETE FROM environments WHERE id = $1", id)
            .execute(&self.0)
            .await
            .context("delete environment")?;

        if res.rows_affected() == 0 {
            return Err(anyhow::anyhow!("environment not found").into());
        }

        Ok(())
    }

    async fn organisation_by_id(&self, id: &Uuid) -> Result<String, EnvironmentsError> {
        sqlx::query_scalar!("SELECT organisation FROM environments WHERE id = $1", id)
            .fetch_optional(&self.0)
            .await
            .map_err(EnvironmentsError::OwnershipLookup)?
            .ok_or(EnvironmentsError::NotFound)
    }
}
