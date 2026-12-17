mod grpc;

use anyhow::Context;
use chrono::{DateTime, Utc};
use forest_domain::apps::{AppCommand, CreatedAppToken, grants_assertions, stream_key};
use forest_infrastructure::runtime::authorize::Authorizer;
use forest_persistence::{projections::apps::TokenCreateRows, repositories::apps::Apps};
use forest_pipeline::{CommandPipeline, Outcome, handled};
use sha2::Digest;
use uuid::Uuid;

#[derive(Clone)]
pub struct CreateAppToken {
    pipeline: CommandPipeline,
    apps: Apps,
    auth: Authorizer,
}

impl CreateAppToken {
    pub fn new(pipeline: CommandPipeline, apps: Apps, auth: Authorizer) -> Self {
        Self {
            pipeline,
            apps,
            auth,
        }
    }

    async fn issues_assertions(&self, app_id: Uuid) -> anyhow::Result<Option<bool>> {
        Ok(self.apps.get(app_id).await?.map(|app| {
            let permissions: Vec<String> =
                serde_json::from_value(app.permissions).unwrap_or_default();
            grants_assertions(&permissions)
        }))
    }

    pub async fn handle(
        &self,
        app_id: Uuid,
        name: String,
        expires_at: Option<DateTime<Utc>>,
    ) -> anyhow::Result<CreatedAppToken> {
        let app = self.apps.get(app_id).await?.context("app not found")?;
        let mut raw_token = None;
        let outcome = self
            .pipeline
            .record_in_with(
                "create_app_token",
                &stream_key(&app.organisation_id, &app.name),
                Some(&app.organisation_id.to_string()),
                |root| {
                    handled(
                        AppCommand::CreateToken {
                            new_id: Uuid::now_v7,
                            name: name.clone(),
                            expires_at,
                        },
                        root,
                    )
                },
                || {
                    let mut raw_bytes = [0u8; 32];
                    rand::fill(&mut raw_bytes[..]);
                    let token = hex::encode(raw_bytes);
                    let token_hash = sha2::Sha256::digest(token.as_bytes()).into();
                    raw_token = Some(token);
                    TokenCreateRows::new(app_id, token_hash, expires_at)
                },
            )
            .await?;
        let token_id = match outcome {
            Outcome::Refused(error) => return Err(error),
            Outcome::Recorded(app) => *app.token_ids.last().expect("the new token is tracked"),
            Outcome::Unchanged(_) => unreachable!("token creation always records or refuses"),
        };

        Ok(CreatedAppToken {
            token_id,
            raw_token: raw_token.expect("projection prepared for the committed token"),
            name,
            expires_at,
            created_at: Utc::now(),
        })
    }
}
