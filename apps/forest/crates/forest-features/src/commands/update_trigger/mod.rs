mod grpc;

use forest_domain::triggers::{TriggerCommand, TriggerPatterns, TriggerTargets, stream_key};
use forest_infrastructure::{
    ports::{org_events::OrgEvents, org_rule_sets::OrgRuleSets},
    runtime::authorize::Authorizer,
};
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
pub struct UpdateTrigger {
    pipeline: CommandPipeline,
    projects: Projects,
    triggers: Triggers,
    events: OrgEvents,
    rule_sets: OrgRuleSets,
    auth: Authorizer,
}

impl UpdateTrigger {
    pub fn new(
        pipeline: CommandPipeline,
        projects: Projects,
        triggers: Triggers,
        events: OrgEvents,
        rule_sets: OrgRuleSets,
        auth: Authorizer,
    ) -> Self {
        Self {
            pipeline,
            projects,
            triggers,
            events,
            rule_sets,
            auth,
        }
    }

    /// The RPC entry: the project named by the request, resolved before anything is written.
    #[allow(clippy::too_many_arguments)]
    pub async fn handle(
        &self,
        organisation: &str,
        project: &str,
        name: &str,
        enabled: Option<bool>,
        patterns: Option<TriggerPatterns>,
        targets: Option<TriggerTargets>,
        force_release: Option<bool>,
        use_pipeline: Option<bool>,
    ) -> Result<TriggerRecord, TriggersError> {
        let project_id = self.projects.id(organisation, project).await?;
        self.handle_in_project(
            project_id,
            name,
            enabled,
            patterns,
            targets,
            force_release,
            use_pipeline,
        )
        .await
    }

    /// The entry a materialiser uses: it already holds the project id.
    #[allow(clippy::too_many_arguments)]
    pub async fn handle_in_project(
        &self,
        project_id: Uuid,
        name: &str,
        enabled: Option<bool>,
        patterns: Option<TriggerPatterns>,
        targets: Option<TriggerTargets>,
        force_release: Option<bool>,
        use_pipeline: Option<bool>,
    ) -> Result<TriggerRecord, TriggersError> {
        let command = TriggerCommand::Update {
            enabled,
            patterns,
            targets,
            force_release,
            use_pipeline,
        };
        let partition = project_id.to_string();
        let outcome = self
            .pipeline
            .record_in(
                "update_trigger",
                &stream_key(&project_id, name),
                Some(&partition),
                |root| handled(command, root),
                TriggerRows,
            )
            .await?;
        match outcome {
            Outcome::Refused(refused) => return Err(refused.into()),
            // read-after-write: the legacy command took this path, read the projection back under the
            // same "trigger not found" it reported then, and never opened a transaction.
            Outcome::Unchanged(_) => {
                return self
                    .triggers
                    .get_by_name(&project_id, name)
                    .await?
                    .ok_or_else(|| TriggersError::Internal(anyhow::anyhow!("trigger not found")));
            }
            Outcome::Recorded(_) => {}
        }

        // read-after-write: the row this transaction just wrote is what the API answers with, which
        // only holds while the projection runs in that transaction.
        self.triggers
            .get_by_name(&project_id, name)
            .await?
            .ok_or_else(|| {
                TriggersError::Internal(anyhow::anyhow!(
                    "trigger projection not found after update"
                ))
            })
    }
}
