use anyhow::bail;
use chrono::{DateTime, Utc};
use mire::Command;
use uuid::Uuid;

use super::{AppAggregate, AppEvent, AppStatus};

pub struct CreateAppParams {
    pub organisation_id: Uuid,
    pub name: String,
    pub description: Option<String>,
    pub permissions: serde_json::Value,
    pub created_by: Uuid,
}

pub enum AppCommand {
    Create {
        new_id: fn() -> Uuid,
        params: CreateAppParams,
    },
    SetSuspended(bool),
    Delete,
    CreateToken {
        new_id: fn() -> Uuid,
        name: String,
        expires_at: Option<DateTime<Utc>>,
    },
    RevokeToken(Uuid),
}

impl Command for AppCommand {
    type Aggregate = AppAggregate;
    type Error = anyhow::Error;
    type Events = Option<AppEvent>;

    fn handle(self, app: &AppAggregate) -> anyhow::Result<Self::Events> {
        match self {
            Self::Create { new_id, params } => app.create(new_id, params).map(Some),
            Self::SetSuspended(suspended) => app.set_suspended(suspended),
            Self::Delete => app.delete().map(Some),
            Self::CreateToken {
                new_id,
                name,
                expires_at,
            } => app.create_token(new_id, name, expires_at).map(Some),
            Self::RevokeToken(token_id) => app.revoke_token(token_id).map(Some),
        }
    }
}

impl AppAggregate {
    fn create(&self, new_id: fn() -> Uuid, params: CreateAppParams) -> anyhow::Result<AppEvent> {
        match self.status {
            AppStatus::Active => bail!("app '{}' already exists", params.name),
            AppStatus::Deleted => bail!("app '{}' has been deleted", params.name),
            AppStatus::NonExistent => {}
        }
        Ok(AppEvent::Created {
            app_id: new_id(),
            organisation_id: params.organisation_id,
            name: params.name,
            description: params.description,
            permissions: params.permissions,
            created_by: params.created_by,
        })
    }

    fn set_suspended(&self, suspended: bool) -> anyhow::Result<Option<AppEvent>> {
        self.require_active()?;
        Ok(if suspended == self.suspended {
            None
        } else if suspended {
            Some(AppEvent::Suspended)
        } else {
            Some(AppEvent::Unsuspended)
        })
    }

    fn delete(&self) -> anyhow::Result<AppEvent> {
        match self.status {
            AppStatus::NonExistent => bail!("app does not exist"),
            AppStatus::Deleted => bail!("app is already deleted"),
            AppStatus::Active => Ok(AppEvent::Deleted),
        }
    }

    fn create_token(
        &self,
        new_id: fn() -> Uuid,
        name: String,
        expires_at: Option<DateTime<Utc>>,
    ) -> anyhow::Result<AppEvent> {
        self.require_active()?;
        if self.suspended {
            bail!("cannot create token for suspended app");
        }
        Ok(AppEvent::TokenCreated {
            token_id: new_id(),
            name,
            expires_at: expires_at.map(|dt| dt.to_rfc3339()),
        })
    }

    fn revoke_token(&self, token_id: Uuid) -> anyhow::Result<AppEvent> {
        self.require_active()?;
        Ok(AppEvent::TokenRevoked { token_id })
    }

    fn require_active(&self) -> anyhow::Result<()> {
        match self.status {
            AppStatus::NonExistent => bail!("app does not exist"),
            AppStatus::Deleted => bail!("app has been deleted"),
            AppStatus::Active => Ok(()),
        }
    }
}
