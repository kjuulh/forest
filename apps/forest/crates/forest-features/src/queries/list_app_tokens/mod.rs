mod grpc;

use forest_infrastructure::runtime::authorize::Authorizer;
use forest_persistence::repositories::apps::{AppTokenInfo, Apps};
use uuid::Uuid;

#[derive(Clone)]
pub struct ListAppTokens {
    apps: Apps,
    auth: Authorizer,
}

impl ListAppTokens {
    pub fn new(apps: Apps, auth: Authorizer) -> Self {
        Self { apps, auth }
    }

    pub async fn handle(&self, app_id: Uuid) -> anyhow::Result<Vec<AppTokenInfo>> {
        self.apps.list_tokens(app_id).await
    }
}
