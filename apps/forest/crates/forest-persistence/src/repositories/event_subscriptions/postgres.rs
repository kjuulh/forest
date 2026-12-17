use anyhow::Context;
use async_trait::async_trait;
use sqlx::PgPool;

use super::{
    CreateSubscriptionParams, EventSubscriptionRepository, EventSubscriptionsError,
    SubscriptionRecord, UpdateSubscriptionParams,
};

pub struct PgEventSubscriptions(PgPool);

impl PgEventSubscriptions {
    pub fn new(db: PgPool) -> Self {
        Self(db)
    }
}

#[async_trait]
impl EventSubscriptionRepository for PgEventSubscriptions {
    async fn create(
        &self,
        params: CreateSubscriptionParams,
    ) -> Result<SubscriptionRecord, EventSubscriptionsError> {
        Ok(sqlx::query_as!(
            SubscriptionRecord,
            r#"INSERT INTO event_subscriptions
                (organisation, name, resource_types, actions, projects,
                 created_by_app_id, created_by_user_id, cursor)
               VALUES ($1, $2, $3, $4, $5, $6, $7,
                       CASE WHEN $8 THEN COALESCE(
                           (SELECT max(sequence) FROM org_events WHERE organisation = $1), 0)
                       ELSE 0 END)
               RETURNING id, organisation, name, resource_types, actions, projects,
                         status, cursor, created_at, updated_at"#,
            params.organisation,
            params.name,
            &params.resource_types,
            &params.actions,
            &params.projects,
            params.created_by_app_id,
            params.created_by_user_id,
            params.from_latest,
        )
        .fetch_one(&self.0)
        .await
        .context("create event subscription")?)
    }

    async fn get(
        &self,
        organisation: &str,
        name: &str,
    ) -> Result<Option<SubscriptionRecord>, EventSubscriptionsError> {
        Ok(sqlx::query_as!(
            SubscriptionRecord,
            r#"SELECT id, organisation, name, resource_types, actions, projects,
                      status, cursor, created_at, updated_at
               FROM event_subscriptions
               WHERE organisation = $1 AND name = $2"#,
            organisation,
            name,
        )
        .fetch_optional(&self.0)
        .await
        .context("get event subscription")?)
    }

    async fn list(
        &self,
        organisation: &str,
    ) -> Result<Vec<SubscriptionRecord>, EventSubscriptionsError> {
        Ok(sqlx::query_as!(
            SubscriptionRecord,
            r#"SELECT id, organisation, name, resource_types, actions, projects,
                      status, cursor, created_at, updated_at
               FROM event_subscriptions
               WHERE organisation = $1
               ORDER BY name"#,
            organisation,
        )
        .fetch_all(&self.0)
        .await
        .context("list event subscriptions")?)
    }

    async fn update(
        &self,
        organisation: &str,
        name: &str,
        params: UpdateSubscriptionParams,
    ) -> Result<SubscriptionRecord, EventSubscriptionsError> {
        let UpdateSubscriptionParams {
            status,
            update_filters,
            resource_types,
            actions,
            projects,
        } = params;

        Ok(sqlx::query_as!(
            SubscriptionRecord,
            r#"UPDATE event_subscriptions SET
                status = COALESCE($3, status),
                resource_types = CASE WHEN $4 THEN $5 ELSE resource_types END,
                actions = CASE WHEN $4 THEN $6 ELSE actions END,
                projects = CASE WHEN $4 THEN $7 ELSE projects END,
                updated_at = now()
               WHERE organisation = $1 AND name = $2
               RETURNING id, organisation, name, resource_types, actions, projects,
                         status, cursor, created_at, updated_at"#,
            organisation,
            name,
            status.as_deref(),
            update_filters,
            &resource_types,
            &actions,
            &projects,
        )
        .fetch_one(&self.0)
        .await
        .context("update event subscription")?)
    }

    async fn delete(&self, organisation: &str, name: &str) -> Result<(), EventSubscriptionsError> {
        let res = sqlx::query!(
            "DELETE FROM event_subscriptions WHERE organisation = $1 AND name = $2",
            organisation,
            name,
        )
        .execute(&self.0)
        .await
        .context("delete event subscription")?;

        if res.rows_affected() == 0 {
            return Err(anyhow::anyhow!("subscription not found").into());
        }

        Ok(())
    }

    async fn acknowledge(
        &self,
        organisation: &str,
        name: &str,
        sequence: i64,
    ) -> Result<i64, EventSubscriptionsError> {
        Ok(sqlx::query_scalar!(
            r#"UPDATE event_subscriptions
               SET cursor = GREATEST(cursor, $3), updated_at = now()
               WHERE organisation = $1 AND name = $2
               RETURNING cursor"#,
            organisation,
            name,
            sequence,
        )
        .fetch_one(&self.0)
        .await
        .context("acknowledge events")?)
    }
}
