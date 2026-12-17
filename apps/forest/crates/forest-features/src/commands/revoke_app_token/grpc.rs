use forest_grpc_interface::{RevokeAppTokenRequest, RevokeAppTokenResponse};
use forest_grpc_mapping::apps as wire;
use tonic::{Request, Response, Status};

use super::RevokeAppToken;

impl RevokeAppToken {
    pub async fn grpc(
        &self,
        request: Request<RevokeAppTokenRequest>,
    ) -> Result<Response<RevokeAppTokenResponse>, Status> {
        let actor = self.auth.actor(request.extensions())?;
        self.auth.require_app_user(&actor)?;
        let req = request.into_inner();

        let token_id = wire::token_id(&req.token_id)?;
        let org_id = wire::owner(self.apps.token_organisation_id(token_id).await)?;
        self.auth.require_org_member_by_id(&actor, org_id).await?;

        self.handle(token_id).await.map_err(wire::to_status)?;
        Ok(Response::new(RevokeAppTokenResponse {}))
    }
}
