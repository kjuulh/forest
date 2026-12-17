use forest_grpc_interface::{SetOrganisationVisibilityRequest, SetOrganisationVisibilityResponse};
use forest_grpc_mapping::organisations as wire;
use forest_grpc_mapping::projects;
use forest_infrastructure::runtime::authorize::audit_visibility_change;
use tonic::{Request, Response, Status};

use super::SetOrganisationVisibility;

impl SetOrganisationVisibility {
    pub async fn grpc(
        &self,
        request: Request<SetOrganisationVisibilityRequest>,
    ) -> Result<Response<SetOrganisationVisibilityResponse>, Status> {
        let actor = self.auth.actor(request.extensions())?;
        let req = request.into_inner();
        let visibility = projects::visibility(&req.visibility)?;
        self.auth
            .require_visibility_admin(&actor, &req.organisation)
            .await?;
        self.handle(&req.organisation, visibility)
            .await
            .map_err(wire::set_visibility_status)?;
        audit_visibility_change(
            &actor,
            &req.organisation,
            "organisation",
            visibility.as_str(),
        );
        Ok(Response::new(SetOrganisationVisibilityResponse {}))
    }
}
