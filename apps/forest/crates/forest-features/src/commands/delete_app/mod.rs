mod grpc;

use anyhow::Context;
use forest_domain::apps::{AppCommand, stream_key};
use forest_infrastructure::runtime::authorize::Authorizer;
use forest_persistence::{projections::apps::AppRows, repositories::apps::Apps};
use forest_pipeline::{CommandPipeline, Outcome, handled};
use uuid::Uuid;

#[derive(Clone)]
pub struct DeleteApp {
    pipeline: CommandPipeline,
    apps: Apps,
    auth: Authorizer,
}

impl DeleteApp {
    pub fn new(pipeline: CommandPipeline, apps: Apps, auth: Authorizer) -> Self {
        Self {
            pipeline,
            apps,
            auth,
        }
    }

    pub async fn handle(&self, app_id: Uuid) -> anyhow::Result<()> {
        let app = self.apps.get(app_id).await?.context("app not found")?;
        let outcome = self
            .pipeline
            .record_in(
                "delete_app",
                &stream_key(&app.organisation_id, &app.name),
                Some(&app.organisation_id.to_string()),
                |root| handled(AppCommand::Delete, root),
                AppRows::App(app_id),
            )
            .await?;
        match outcome {
            Outcome::Refused(error) => Err(error),
            Outcome::Recorded(_) | Outcome::Unchanged(_) => Ok(()),
        }
    }
}
