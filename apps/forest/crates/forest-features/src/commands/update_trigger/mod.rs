mod grpc;

use forest_domain::triggers::{
    TriggerCommand, TriggerPatterns, TriggerStatus, TriggerTargets, stream_key,
};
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
use forest_pipeline::{CommandBatch, CommandPipeline, Outcome, handled};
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
        let command = Self::command(enabled, patterns, targets, force_release, use_pipeline);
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
        let missing = match outcome {
            Outcome::Refused(refused) => return Err(refused.into()),
            Outcome::Unchanged(_) => "trigger not found",
            Outcome::Recorded(_) => "trigger projection not found after update",
        };

        // The RPC still replies with the committed projection, including on a no-op.
        self.triggers
            .get_by_name(&project_id, name)
            .await?
            .ok_or_else(|| TriggersError::Internal(anyhow::anyhow!(missing)))
    }

    /// Updates a trigger in the caller's transaction without detaching it from its rule set.
    #[allow(clippy::too_many_arguments)]
    pub async fn handle_in_batch(
        batch: &mut CommandBatch<'_>,
        project_id: Uuid,
        name: &str,
        enabled: Option<bool>,
        patterns: Option<TriggerPatterns>,
        targets: Option<TriggerTargets>,
        force_release: Option<bool>,
        use_pipeline: Option<bool>,
    ) -> Result<(), TriggersError> {
        let command = Self::command(enabled, patterns, targets, force_release, use_pipeline);
        let partition = project_id.to_string();
        let outcome = batch
            .record_in(
                "update_trigger",
                &stream_key(&project_id, name),
                Some(&partition),
                |root| handled(command, root),
                TriggerRows,
            )
            .await?;
        match outcome {
            Outcome::Refused(refused) => Err(refused.into()),
            // A no-op decision does not check existence. Use the transaction's aggregate instead
            // of reading the projection back through the pool.
            Outcome::Unchanged(trigger) if trigger.status != TriggerStatus::Active => Err(
                TriggersError::Internal(anyhow::anyhow!("trigger not found")),
            ),
            Outcome::Recorded(_) | Outcome::Unchanged(_) => Ok(()),
        }
    }

    fn command(
        enabled: Option<bool>,
        patterns: Option<TriggerPatterns>,
        targets: Option<TriggerTargets>,
        force_release: Option<bool>,
        use_pipeline: Option<bool>,
    ) -> TriggerCommand {
        TriggerCommand::Update {
            enabled,
            patterns,
            targets,
            force_release,
            use_pipeline,
        }
    }
}
