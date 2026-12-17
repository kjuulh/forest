mod grpc;

use anyhow::Context;
use forest_domain::apps::{AppCommand, CreateAppParams, stream_key};
use forest_infrastructure::runtime::authorize::Authorizer;
use forest_persistence::{
    projections::apps::AppRows,
    repositories::apps::{AppInfo, Apps},
};
use forest_pipeline::{CommandPipeline, Outcome, handled};
use uuid::Uuid;

#[derive(Clone)]
pub struct CreateApp {
    pipeline: CommandPipeline,
    apps: Apps,
    auth: Authorizer,
}

impl CreateApp {
    pub fn new(pipeline: CommandPipeline, apps: Apps, auth: Authorizer) -> Self {
        Self {
            pipeline,
            apps,
            auth,
        }
    }

    pub async fn handle(
        &self,
        organisation_id: Uuid,
        name: String,
        description: Option<String>,
        permissions: serde_json::Value,
        created_by: Uuid,
    ) -> anyhow::Result<AppInfo> {
        let key = stream_key(&organisation_id, &name);
        let outcome = self
            .pipeline
            .record_in(
                "create_app",
                &key,
                Some(&organisation_id.to_string()),
                |root| {
                    handled(
                        AppCommand::Create {
                            new_id: Uuid::now_v7,
                            params: CreateAppParams {
                                organisation_id,
                                name,
                                description,
                                permissions,
                                created_by,
                            },
                        },
                        root,
                    )
                },
                AppRows::Create,
            )
            .await?;
        let app_id = match outcome {
            Outcome::Refused(error) => return Err(error),
            Outcome::Recorded(app) => app.app_id.expect("a created app has an id"),
            Outcome::Unchanged(_) => unreachable!("create always records or refuses"),
        };

        // read-after-write: the response uses the database-assigned creation timestamp.
        self.apps
            .get(app_id)
            .await?
            .context("app projection not found after create")
    }
}
