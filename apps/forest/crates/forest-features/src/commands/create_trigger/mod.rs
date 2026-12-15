mod grpc;

use forest_domain::triggers::{TriggerCommand, TriggerPatterns, TriggerTargets, stream_key};
use forest_infrastructure::{ports::org_events::OrgEvents, runtime::authorize::Authorizer};
use forest_persistence::{
    projections::triggers::TriggerRows,
    repositories::{
        projects::Projects,
        triggers::{TriggerRecord, Triggers, TriggersError},
    },
};
use forest_pipeline::{CommandPipeline, Outcome, handled};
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
        self.handle_in_project(
            project_id,
            name,
            patterns,
            targets,
            force_release,
            use_pipeline,
        )
        .await
    }

    /// The entry a materialiser uses: it already holds the project id.
    pub async fn handle_in_project(
        &self,
        project_id: Uuid,
        name: String,
        patterns: TriggerPatterns,
        targets: TriggerTargets,
        force_release: bool,
        use_pipeline: bool,
    ) -> Result<TriggerRecord, TriggersError> {
        let command = TriggerCommand::Create {
            trigger_id: Uuid::now_v7(),
            project_id,
            name: name.clone(),
            patterns,
            targets,
            force_release,
            use_pipeline,
        };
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
}
