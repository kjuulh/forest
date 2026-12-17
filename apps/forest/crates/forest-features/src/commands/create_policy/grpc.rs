use anyhow::Context;
use forest_domain::policies::aggregate::RESOURCE_TYPE;
use forest_grpc_interface::{CreatePolicyRequest, CreatePolicyResponse};
use forest_grpc_mapping::{
    error::{approver_status, legacy_internal_status},
    policies as wire,
    projects::{project_status, required_project},
};
use forest_infrastructure::ports::org_events::OrgEvent;
use tonic::{Request, Response, Status};

use super::CreatePolicy;

impl CreatePolicy {
    pub async fn grpc(
        &self,
        request: Request<CreatePolicyRequest>,
    ) -> Result<Response<CreatePolicyResponse>, Status> {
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

        let config = wire::create_config(req.policy_type, req.config)?;
        self.approvers
            .require_policy_approvers(&project.organisation, &req.name, &config)
            .await
            .map_err(approver_status)?;

        let record = self
            .handle(project_id, req.name, wire::config_params(&config)?)
            .await
            .context("create policy")
            .map_err(legacy_internal_status)?;

        self.events
            .emit(OrgEvent {
                organisation: project.organisation,
                project: project.project,
                resource_type: RESOURCE_TYPE,
                action: "created",
                resource_id: record.id.to_string(),
                metadata: [("name".into(), record.name.clone())].into(),
            })
            .await;

        Ok(Response::new(CreatePolicyResponse {
            policy: Some(wire::to_proto(record)),
        }))
    }
}
