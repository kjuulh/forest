use forest_domain::destinations::release_project;
use forest_grpc_interface as pb;
use forest_grpc_mapping::{destinations as wire, error::GrpcErrorExt};
use tonic::{Request, Response, Status};

use super::UpdateDestination;
use crate::commands::destination_support;

impl UpdateDestination {
    pub async fn grpc(
        &self,
        request: Request<pb::UpdateDestinationRequest>,
    ) -> Result<Response<pb::UpdateDestinationResponse>, Status> {
        let actor = self.auth.actor(request.extensions())?;
        let req = request.into_inner();
        if req.organisation.is_empty() {
            return Err(Status::invalid_argument("organisation is required"));
        }
        self.auth
            .require_org_member(&actor, &req.organisation)
            .await?;
        let warnings = destination_support::check_references(
            self.metadata.policy(),
            &req.organisation,
            &req.name,
            &req.metadata,
        )?;
        release_project(&req.metadata).map_err(Status::invalid_argument)?;
        let changes_metadata = !(req.merge_metadata && req.metadata.is_empty());
        let keys = req.set_sensitive_keys.then_some(req.sensitive_keys);
        if changes_metadata || keys.is_some() {
            self.check_change(
                &actor,
                &req.organisation,
                &req.name,
                &req.metadata,
                req.merge_metadata,
                keys.as_deref(),
            )
            .await?;
        }
        self.handle(
            &req.organisation,
            &req.name,
            changes_metadata.then_some((req.metadata, req.merge_metadata)),
            keys,
        )
        .await
        .to_internal_error()?;
        Ok(Response::new(wire::updated(warnings)))
    }
}
