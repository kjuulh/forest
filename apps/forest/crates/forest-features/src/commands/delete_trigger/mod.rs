mod grpc;

use forest_domain::triggers::{TriggerCommand, stream_key};
use forest_infrastructure::{
    ports::{org_events::OrgEvents, org_rule_sets::OrgRuleSets},
    runtime::authorize::Authorizer,
};
use forest_persistence::{
    projections::triggers::TriggerRows,
    repositories::{projects::Projects, triggers::TriggersError},
};
use forest_pipeline::{CommandBatch, CommandPipeline, Outcome, handled};
use uuid::Uuid;

#[derive(Clone)]
pub struct DeleteTrigger {
    pipeline: CommandPipeline,
    projects: Projects,
    events: OrgEvents,
    rule_sets: OrgRuleSets,
    auth: Authorizer,
}

impl DeleteTrigger {
    pub fn new(
        pipeline: CommandPipeline,
        projects: Projects,
        events: OrgEvents,
        rule_sets: OrgRuleSets,
        auth: Authorizer,
    ) -> Self {
        Self {
            pipeline,
            projects,
            events,
            rule_sets,
            auth,
        }
    }

    /// The RPC entry: the project named by the request, resolved before anything is written.
    pub async fn handle(
        &self,
        organisation: &str,
        project: &str,
        name: &str,
    ) -> Result<(), TriggersError> {
        let project_id = self.projects.id(organisation, project).await?;
        let partition = project_id.to_string();
        let outcome = self
            .pipeline
            .record_in(
                "delete_trigger",
                &stream_key(&project_id, name),
                Some(&partition),
                |root| handled(TriggerCommand::Delete, root),
                TriggerRows,
            )
            .await?;
        match outcome {
            Outcome::Refused(refused) => Err(refused.into()),
            Outcome::Recorded(_) | Outcome::Unchanged(_) => Ok(()),
        }
    }

    /// Deletes a trigger in the caller's transaction without starting another reconciliation.
    pub async fn handle_in_batch(
        batch: &mut CommandBatch<'_>,
        project_id: Uuid,
        name: &str,
    ) -> Result<(), TriggersError> {
        let partition = project_id.to_string();
        let outcome = batch
            .record_in(
                "delete_trigger",
                &stream_key(&project_id, name),
                Some(&partition),
                |root| handled(TriggerCommand::Delete, root),
                TriggerRows,
            )
            .await?;
        match outcome {
            Outcome::Refused(refused) => Err(refused.into()),
            Outcome::Recorded(_) | Outcome::Unchanged(_) => Ok(()),
        }
    }
}
