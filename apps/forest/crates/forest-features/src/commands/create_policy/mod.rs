mod grpc;

use anyhow::Context;
use forest_domain::policies::aggregate::{
    CreatePolicyParams, PolicyCommand, UpdatePolicyConfigParams, stream_key,
};
use forest_infrastructure::{ports::org_events::OrgEvents, runtime::authorize::Authorizer};
use forest_persistence::{
    projections::policies::PolicyRows,
    repositories::{
        approvers::Approvers,
        policies::{Policies, PolicyRecord},
        projects::Projects,
    },
};
use forest_pipeline::{CommandPipeline, Outcome, handled};
use uuid::Uuid;

#[derive(Clone)]
pub struct CreatePolicy {
    pipeline: CommandPipeline,
    projects: Projects,
    policies: Policies,
    approvers: Approvers,
    events: OrgEvents,
    auth: Authorizer,
}

impl CreatePolicy {
    pub fn new(
        pipeline: CommandPipeline,
        projects: Projects,
        policies: Policies,
        approvers: Approvers,
        events: OrgEvents,
        auth: Authorizer,
    ) -> Self {
        Self {
            pipeline,
            projects,
            policies,
            approvers,
            events,
            auth,
        }
    }

    pub async fn handle(
        &self,
        project_id: Uuid,
        name: String,
        config: UpdatePolicyConfigParams,
    ) -> anyhow::Result<PolicyRecord> {
        let key = stream_key(&project_id, &name);
        let command = PolicyCommand::Create {
            params: CreatePolicyParams {
                policy_id: Uuid::now_v7(),
                project_id,
                name,
                policy_type: config.policy_type,
                config: config.config,
            },
            enabled: true,
        };
        let partition = project_id.to_string();
        let state = match self
            .pipeline
            .record_in(
                "create_policy",
                &key,
                Some(&partition),
                |root| handled(command, root),
                PolicyRows,
            )
            .await?
        {
            Outcome::Recorded(state) | Outcome::Unchanged(state) => state,
            Outcome::Refused(error) => return Err(error),
        };
        // read-after-write: the response uses the timestamps assigned by PostgreSQL.
        self.policies
            .get_by_name(&project_id, &state.name)
            .await?
            .context("policy projection not found after create")
    }
}
