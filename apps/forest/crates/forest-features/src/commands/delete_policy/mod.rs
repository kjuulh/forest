mod grpc;

use forest_domain::policies::aggregate::{PolicyCommand, stream_key};
use forest_infrastructure::{
    ports::{org_events::OrgEvents, org_rule_sets::OrgRuleSets},
    runtime::authorize::Authorizer,
};
use forest_persistence::{projections::policies::PolicyRows, repositories::projects::Projects};
use forest_pipeline::{CommandPipeline, Outcome, handled};
use uuid::Uuid;

#[derive(Clone)]
pub struct DeletePolicy {
    pipeline: CommandPipeline,
    projects: Projects,
    rule_sets: OrgRuleSets,
    events: OrgEvents,
    auth: Authorizer,
}

impl DeletePolicy {
    pub fn new(
        pipeline: CommandPipeline,
        projects: Projects,
        rule_sets: OrgRuleSets,
        events: OrgEvents,
        auth: Authorizer,
    ) -> Self {
        Self {
            pipeline,
            projects,
            rule_sets,
            events,
            auth,
        }
    }

    pub async fn handle(&self, project_id: &Uuid, name: &str) -> anyhow::Result<()> {
        let partition = project_id.to_string();
        match self
            .pipeline
            .record_in(
                "delete_policy",
                &stream_key(project_id, name),
                Some(&partition),
                |root| handled(PolicyCommand::Delete, root),
                PolicyRows,
            )
            .await?
        {
            Outcome::Recorded(_) | Outcome::Unchanged(_) => Ok(()),
            Outcome::Refused(error) => Err(error),
        }
    }
}
