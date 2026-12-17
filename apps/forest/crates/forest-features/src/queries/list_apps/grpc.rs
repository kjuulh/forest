use forest_grpc_interface::{ListAppsRequest, ListAppsResponse};
use forest_grpc_mapping::{apps as wire, organisations::organisation_id};
use tonic::{Request, Response, Status};

use super::ListApps;

impl ListApps {
    pub async fn grpc(
        &self,
        request: Request<ListAppsRequest>,
    ) -> Result<Response<ListAppsResponse>, Status> {
        let actor = self.auth.actor(request.extensions())?;
        let req = request.into_inner();

        let org_id = organisation_id(&req.organisation_id)?;
        self.auth.require_org_member_by_id(&actor, org_id).await?;

        let apps = self.handle(org_id).await.map_err(wire::to_status)?;
        Ok(Response::new(ListAppsResponse {
            apps: apps.into_iter().map(wire::to_proto).collect(),
        }))
    }
}
