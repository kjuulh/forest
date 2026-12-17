use forest_grpc_interface::{SuspendAppRequest, SuspendAppResponse};
use forest_grpc_mapping::apps as wire;
use tonic::{Request, Response, Status};

use super::SuspendApp;

impl SuspendApp {
    pub async fn grpc(
        &self,
        request: Request<SuspendAppRequest>,
    ) -> Result<Response<SuspendAppResponse>, Status> {
        let actor = self.auth.actor(request.extensions())?;
        self.auth.require_app_user(&actor)?;
        let req = request.into_inner();

        let app_id = wire::app_id(&req.app_id)?;
        let org_id = wire::owner(self.apps.organisation_id(app_id).await)?;
        self.auth.require_org_member_by_id(&actor, org_id).await?;

        self.handle(app_id, req.suspended)
            .await
            .map_err(wire::to_status)?;
        Ok(Response::new(SuspendAppResponse {}))
    }
}
