mod grpc;

use forest_infrastructure::runtime::authorize::Authorizer;
use forest_persistence::repositories::apps::{AppInfo, Apps};
use uuid::Uuid;

#[derive(Clone)]
pub struct ListApps {
    apps: Apps,
    auth: Authorizer,
}

impl ListApps {
    pub fn new(apps: Apps, auth: Authorizer) -> Self {
        Self { apps, auth }
    }

    pub async fn handle(&self, org_id: Uuid) -> anyhow::Result<Vec<AppInfo>> {
        self.apps.list(org_id).await
    }
}
