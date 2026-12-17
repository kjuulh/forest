use forest_grpc_interface::{CreateAppTokenRequest, CreateAppTokenResponse};
use forest_grpc_mapping::apps as wire;
use tonic::{Request, Response, Status};

use super::CreateAppToken;

impl CreateAppToken {
    pub async fn grpc(
        &self,
        request: Request<CreateAppTokenRequest>,
    ) -> Result<Response<CreateAppTokenResponse>, Status> {
        let actor = self.auth.actor(request.extensions())?;
        self.auth.require_app_user(&actor)?;
        let has_session = self.auth.has_user_session(request.extensions());
        let req = request.into_inner();

        let app_id = wire::app_id(&req.app_id)?;
        let org_id = wire::owner(self.apps.organisation_id(app_id).await)?;
        self.auth.require_org_member_by_id(&actor, org_id).await?;

        let issues_assertions = self
            .issues_assertions(app_id)
            .await
            .map_err(wire::to_status)?
            .ok_or_else(wire::app_not_found)?;
        if issues_assertions {
            self.auth
                .require_app_admin_session(has_session, &actor, org_id)
                .await?;
        }
        let expires_at = wire::app_token_expiry(req.expires_in_seconds, issues_assertions)?;

        let created = self
            .handle(app_id, req.name, expires_at)
            .await
            .map_err(wire::to_status)?;
        Ok(Response::new(wire::created_token_response(created)))
    }
}
