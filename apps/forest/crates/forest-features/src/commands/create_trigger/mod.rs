mod grpc;

use forest_domain::triggers::{TriggerCommand, TriggerPatterns, TriggerTargets, stream_key};
use forest_infrastructure::{ports::org_events::OrgEvents, runtime::authorize::Authorizer};
use forest_persistence::{
    projections::triggers::{TriggerCreateRows, TriggerRows},
    repositories::{
        projects::Projects,
        triggers::{TriggerRecord, Triggers, TriggersError},
    },
};
use forest_pipeline::{CommandBatch, CommandPipeline, Outcome, handled};
use uuid::Uuid;

#[derive(Clone)]
pub struct CreateTrigger {
    pipeline: CommandPipeline,
    projects: Projects,
    triggers: Triggers,
    events: OrgEvents,
    auth: Authorizer,
}

impl CreateTrigger {
    pub fn new(
        pipeline: CommandPipeline,
        projects: Projects,
        triggers: Triggers,
        events: OrgEvents,
        auth: Authorizer,
    ) -> Self {
        Self {
            pipeline,
            projects,
            triggers,
            events,
            auth,
        }
    }

    /// The RPC entry: the project named by the request, resolved before anything is written.
    pub async fn handle(
        &self,
        organisation: &str,
        project: &str,
        name: String,
        patterns: TriggerPatterns,
        targets: TriggerTargets,
        force_release: bool,
        use_pipeline: bool,
    ) -> Result<TriggerRecord, TriggersError> {
        let project_id = self.projects.id(organisation, project).await?;
        let command = Self::command(
            project_id,
            name.clone(),
            patterns,
            targets,
            force_release,
            use_pipeline,
        );
        let partition = project_id.to_string();
        let outcome = self
            .pipeline
            .record_in(
                "create_trigger",
                &stream_key(&project_id, &name),
                Some(&partition),
                |root| handled(command, root),
                TriggerRows,
            )
            .await?;
        if let Outcome::Refused(refused) = outcome {
            return Err(refused.into());
        }

        // read-after-write: the row this transaction just wrote is what the API answers with, which
        // only holds while the projection runs in that transaction.
        self.triggers
            .get_by_name(&project_id, &name)
            .await?
            .ok_or_else(|| {
                TriggersError::Internal(anyhow::anyhow!(
                    "trigger projection not found after create"
                ))
            })
    }

    /// Writes a preset's trigger and its ownership in the caller's transaction.
    #[allow(clippy::too_many_arguments)]
    pub async fn handle_in_batch(
        batch: &mut CommandBatch<'_>,
        rule_set_id: Uuid,
        project_id: Uuid,
        name: String,
        patterns: TriggerPatterns,
        targets: TriggerTargets,
        force_release: bool,
        use_pipeline: bool,
    ) -> Result<(), TriggersError> {
        let key = stream_key(&project_id, &name);
        let partition = project_id.to_string();
        let command = Self::command(
            project_id,
            name,
            patterns,
            targets,
            force_release,
            use_pipeline,
        );
        let outcome = batch
            .record_in(
                "create_trigger",
                &key,
                Some(&partition),
                |root| handled(command, root),
                TriggerCreateRows(rule_set_id),
            )
            .await?;
        match outcome {
            Outcome::Refused(refused) => Err(refused.into()),
            Outcome::Recorded(_) | Outcome::Unchanged(_) => Ok(()),
        }
    }

    fn command(
        project_id: Uuid,
        name: String,
        patterns: TriggerPatterns,
        targets: TriggerTargets,
        force_release: bool,
        use_pipeline: bool,
    ) -> TriggerCommand {
        TriggerCommand::Create {
            trigger_id: Uuid::now_v7(),
            project_id,
            name,
            patterns,
            targets,
            force_release,
            use_pipeline,
        }
    }
}
