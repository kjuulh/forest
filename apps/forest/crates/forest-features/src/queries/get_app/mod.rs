mod grpc;

use forest_infrastructure::runtime::authorize::Authorizer;
use forest_persistence::repositories::apps::{AppInfo, Apps};
use uuid::Uuid;

#[derive(Clone)]
pub struct GetApp {
    apps: Apps,
    auth: Authorizer,
}

impl GetApp {
    pub fn new(apps: Apps, auth: Authorizer) -> Self {
        Self { apps, auth }
    }

    pub async fn handle(&self, app_id: Uuid) -> anyhow::Result<Option<AppInfo>> {
        self.apps.get(app_id).await
    }
}
