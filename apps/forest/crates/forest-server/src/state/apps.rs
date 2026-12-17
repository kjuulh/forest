use forest_features::{
    commands::{
        create_app::CreateApp, create_app_token::CreateAppToken, delete_app::DeleteApp,
        revoke_app_token::RevokeAppToken, suspend_app::SuspendApp,
    },
    queries::{get_app::GetApp, list_app_tokens::ListAppTokens, list_apps::ListApps},
};
use forest_infrastructure::runtime::authorize::Authorizer;
use forest_persistence::repositories::apps::{Apps, PgApps};
use forest_pipeline::CommandPipeline;

use super::State;
use crate::grpc::authorize::ServerAuthorizer;

pub(crate) struct AppFeatures {
    pub create: CreateApp,
    pub get: GetApp,
    pub list: ListApps,
    pub delete: DeleteApp,
    pub suspend: SuspendApp,
    pub create_token: CreateAppToken,
    pub list_tokens: ListAppTokens,
    pub revoke_token: RevokeAppToken,
}

pub(crate) trait AppsState {
    fn apps(&self) -> Apps;
}

impl AppsState for State {
    fn apps(&self) -> Apps {
        Apps::new(PgApps::new(self.db.clone()))
    }
}

pub(crate) trait AppFeaturesState {
    fn app_features(&self) -> AppFeatures;
}

impl AppFeaturesState for State {
    fn app_features(&self) -> AppFeatures {
        let pipeline = CommandPipeline::new(self.event_store.clone());
        let apps = self.apps();
        let auth = Authorizer::new(ServerAuthorizer::new(self.db.clone()));
        AppFeatures {
            create: CreateApp::new(pipeline.clone(), apps.clone(), auth.clone()),
            get: GetApp::new(apps.clone(), auth.clone()),
            list: ListApps::new(apps.clone(), auth.clone()),
            delete: DeleteApp::new(pipeline.clone(), apps.clone(), auth.clone()),
            suspend: SuspendApp::new(pipeline.clone(), apps.clone(), auth.clone()),
            create_token: CreateAppToken::new(pipeline.clone(), apps.clone(), auth.clone()),
            list_tokens: ListAppTokens::new(apps.clone(), auth.clone()),
            revoke_token: RevokeAppToken::new(pipeline, apps, auth),
        }
    }
}
