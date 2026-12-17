use anyhow::Context;
use chrono::{DateTime, Utc};
use mire::{HandledEvent, TransactionalEventHandler};
use sqlx::PgConnection;
use uuid::Uuid;

use forest_domain::apps::{AppAggregate, AppEvent};

/// These rows stay inline: they are not guarded by stream version, and app mutations use
/// the row ID looked up before the command, not the aggregate's ID.
pub enum AppRows {
    Create,
    App(Uuid),
    RevokeToken,
}

impl TransactionalEventHandler for AppRows {
    type Aggregate = AppAggregate;

    async fn handle(
        &self,
        event: HandledEvent<AppEvent>,
        conn: &mut PgConnection,
    ) -> anyhow::Result<()> {
        match (self, event.event) {
            (
                Self::Create,
                AppEvent::Created {
                    app_id,
                    organisation_id,
                    name,
                    description,
                    permissions,
                    created_by,
                },
            ) => {
                sqlx::query(
                    "INSERT INTO apps (id, organisation_id, name, description, permissions, created_by)
                         VALUES ($1, $2, $3, $4, $5, $6)",
                )
                .bind(app_id)
                .bind(organisation_id)
                .bind(name)
                .bind(description)
                .bind(permissions)
                .bind(created_by)
                .execute(conn)
                .await
                .context("insert app projection")?;
            }
            (Self::App(app_id), AppEvent::Deleted) => {
                sqlx::query("DELETE FROM apps WHERE id = $1")
                    .bind(*app_id)
                    .execute(conn)
                    .await
                    .context("delete app projection")?;
            }
            (Self::App(app_id), event @ (AppEvent::Suspended | AppEvent::Unsuspended)) => {
                sqlx::query("UPDATE apps SET suspended = $2, updated_at = now() WHERE id = $1")
                    .bind(*app_id)
                    .bind(matches!(event, AppEvent::Suspended))
                    .execute(conn)
                    .await
                    .context("update app suspension projection")?;
            }
            (Self::RevokeToken, AppEvent::TokenRevoked { token_id }) => {
                sqlx::query("UPDATE app_tokens SET revoked = true WHERE id = $1")
                    .bind(token_id)
                    .execute(conn)
                    .await
                    .context("revoke app token projection")?;
            }
            _ => unreachable!("an app decision must use its matching projection"),
        }
        Ok(())
    }
}

/// Token creation stays inline because the hash is intentionally absent from the event.
pub struct TokenCreateRows {
    app_id: Uuid,
    token_hash: [u8; 32],
    expires_at: Option<DateTime<Utc>>,
}

impl TokenCreateRows {
    pub fn new(app_id: Uuid, token_hash: [u8; 32], expires_at: Option<DateTime<Utc>>) -> Self {
        Self {
            app_id,
            token_hash,
            expires_at,
        }
    }
}

impl TransactionalEventHandler for TokenCreateRows {
    type Aggregate = AppAggregate;

    async fn handle(
        &self,
        event: HandledEvent<AppEvent>,
        conn: &mut PgConnection,
    ) -> anyhow::Result<()> {
        let AppEvent::TokenCreated { token_id, name, .. } = event.event else {
            unreachable!("only token creation projects a token hash");
        };
        sqlx::query(
            "INSERT INTO app_tokens (id, app_id, name, token_hash, expires_at)
                         VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(token_id)
        .bind(self.app_id)
        .bind(name)
        .bind(self.token_hash.as_slice())
        .bind(self.expires_at)
        .execute(conn)
        .await
        .context("insert app token projection")?;
        Ok(())
    }
}
