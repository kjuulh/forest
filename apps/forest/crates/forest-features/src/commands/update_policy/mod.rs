mod grpc;

use anyhow::Context;
use forest_domain::policies::aggregate::{PolicyCommand, UpdatePolicyConfigParams, stream_key};
use forest_infrastructure::{
    ports::{org_events::OrgEvents, org_rule_sets::OrgRuleSets},
    runtime::authorize::Authorizer,
};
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
pub struct UpdatePolicy {
    pipeline: CommandPipeline,
    projects: Projects,
    policies: Policies,
    approvers: Approvers,
    rule_sets: OrgRuleSets,
    events: OrgEvents,
    auth: Authorizer,
}

impl UpdatePolicy {
    pub fn new(
        pipeline: CommandPipeline,
        projects: Projects,
        policies: Policies,
        approvers: Approvers,
        rule_sets: OrgRuleSets,
        events: OrgEvents,
        auth: Authorizer,
    ) -> Self {
        Self {
            pipeline,
            projects,
            policies,
            approvers,
            rule_sets,
            events,
            auth,
        }
    }

    pub async fn handle(
        &self,
        project_id: &Uuid,
        name: &str,
        enabled: Option<bool>,
        config: Option<UpdatePolicyConfigParams>,
    ) -> anyhow::Result<PolicyRecord> {
        let command = PolicyCommand::Update { enabled, config };
        let partition = project_id.to_string();
        let missing = match self
            .pipeline
            .record_in(
                "update_policy",
                &stream_key(project_id, name),
                Some(&partition),
                |root| handled(command, root),
                PolicyRows,
            )
            .await?
        {
            Outcome::Recorded(_) => "policy not found after update",
            Outcome::Unchanged(_) => "policy not found",
            Outcome::Refused(error) => return Err(error),
        };
        // read-after-write: the response needs the stored timestamps, even on a no-op.
        self.policies
            .get_by_name(project_id, name)
            .await?
            .context(missing)
    }
}
