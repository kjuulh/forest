use anyhow::Context;
use forest_grpc_interface::{ListPoliciesRequest, ListPoliciesResponse};
use forest_grpc_mapping::{
    error::legacy_internal_status,
    policies as wire,
    projects::{project_status, required_project},
};
use tonic::{Request, Response, Status};

use super::ListPolicies;

impl ListPolicies {
    pub async fn grpc(
        &self,
        request: Request<ListPoliciesRequest>,
    ) -> Result<Response<ListPoliciesResponse>, Status> {
        let actor = self.auth.actor(request.extensions())?;
        let req = request.into_inner();
        let project = required_project(req.project)?;
        self.auth
            .require_org_member(&actor, &project.organisation)
            .await?;

        let project_id = self
            .projects
            .id(&project.organisation, &project.project)
            .await
            .map_err(project_status)?;

        let records = self
            .handle(&project_id)
            .await
            .context("list policies")
            .map_err(legacy_internal_status)?;

        Ok(Response::new(ListPoliciesResponse {
            policies: records.into_iter().map(wire::to_proto).collect(),
        }))
    }
}
