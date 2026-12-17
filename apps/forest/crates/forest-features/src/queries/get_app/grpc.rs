use forest_grpc_interface::{GetAppRequest, GetAppResponse};
use forest_grpc_mapping::apps as wire;
use tonic::{Request, Response, Status};

use super::GetApp;

impl GetApp {
    pub async fn grpc(
        &self,
        request: Request<GetAppRequest>,
    ) -> Result<Response<GetAppResponse>, Status> {
        let actor = self.auth.actor(request.extensions())?;
        let req = request.into_inner();

        let app_id = wire::app_id(&req.app_id)?;
        let org_id = wire::owner(self.apps.organisation_id(app_id).await)?;
        self.auth.require_org_member_by_id(&actor, org_id).await?;

        let app = self
            .handle(app_id)
            .await
            .map_err(wire::to_status)?
            .ok_or_else(wire::app_not_found)?;
        Ok(Response::new(GetAppResponse {
            app: Some(wire::to_proto(app)),
        }))
    }
}
