use forest_grpc_interface::{ListAppTokensRequest, ListAppTokensResponse};
use forest_grpc_mapping::apps as wire;
use tonic::{Request, Response, Status};

use super::ListAppTokens;

impl ListAppTokens {
    pub async fn grpc(
        &self,
        request: Request<ListAppTokensRequest>,
    ) -> Result<Response<ListAppTokensResponse>, Status> {
        let actor = self.auth.actor(request.extensions())?;
        let req = request.into_inner();

        let app_id = wire::app_id(&req.app_id)?;
        let org_id = wire::owner(self.apps.organisation_id(app_id).await)?;
        self.auth.require_org_member_by_id(&actor, org_id).await?;

        let tokens = self.handle(app_id).await.map_err(wire::to_status)?;
        Ok(Response::new(ListAppTokensResponse {
            tokens: tokens.into_iter().map(wire::token_to_proto).collect(),
        }))
    }
}
