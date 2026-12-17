use forest_domain::apps::grants_assertions;
use forest_grpc_interface::{CreateAppRequest, CreateAppResponse};
use forest_grpc_mapping::{apps as wire, organisations::organisation_id};
use tonic::{Request, Response, Status};

use super::CreateApp;

impl CreateApp {
    pub async fn grpc(
        &self,
        request: Request<CreateAppRequest>,
    ) -> Result<Response<CreateAppResponse>, Status> {
        let actor = self.auth.actor(request.extensions())?;
        let user_id = self.auth.require_app_user(&actor)?;
        let has_session = self.auth.has_user_session(request.extensions());
        let req = request.into_inner();

        let org_id = organisation_id(&req.organisation_id)?;
        self.auth.require_org_member_by_id(&actor, org_id).await?;
        if grants_assertions(&req.permissions) {
            self.auth
                .require_app_admin_session(has_session, &actor, org_id)
                .await?;
        }

        let permissions = wire::permissions(&req.permissions)?;
        let app = self
            .handle(
                org_id,
                req.name,
                wire::description(req.description),
                permissions,
                user_id,
            )
            .await
            .map_err(wire::to_status)?;

        Ok(Response::new(CreateAppResponse {
            app: Some(wire::to_proto(app)),
        }))
    }
}
