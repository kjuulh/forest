mod grpc;

use anyhow::Context;
use forest_domain::apps::{AppCommand, stream_key};
use forest_infrastructure::runtime::authorize::Authorizer;
use forest_persistence::{projections::apps::AppRows, repositories::apps::Apps};
use forest_pipeline::{CommandPipeline, Outcome, handled};
use uuid::Uuid;

#[derive(Clone)]
pub struct RevokeAppToken {
    pipeline: CommandPipeline,
    apps: Apps,
    auth: Authorizer,
}

impl RevokeAppToken {
    pub fn new(pipeline: CommandPipeline, apps: Apps, auth: Authorizer) -> Self {
        Self {
            pipeline,
            apps,
            auth,
        }
    }

    pub async fn handle(&self, token_id: Uuid) -> anyhow::Result<()> {
        let app_id = self
            .apps
            .token_app_id(token_id)
            .await?
            .context("token not found")?;
        let app = self.apps.get(app_id).await?.context("app not found")?;
        let outcome = self
            .pipeline
            .record_in(
                "revoke_app_token",
                &stream_key(&app.organisation_id, &app.name),
                Some(&app.organisation_id.to_string()),
                |root| handled(AppCommand::RevokeToken(token_id), root),
                AppRows::RevokeToken,
            )
            .await?;
        match outcome {
            Outcome::Refused(error) => Err(error),
            Outcome::Recorded(_) | Outcome::Unchanged(_) => Ok(()),
        }
    }
}
