use anyhow::Context;
use forest_domain::{
    approvers::of_stages,
    org_presets::rules::{OrgRuleSetInput, OrgRuleSetRecord, validate_rule_set_input},
    policies::config::ApprovalConfig,
};
use forest_infrastructure::ports::org_events::{OrgEvent, OrgEvents};
use forest_persistence::repositories::{
    approvers::{ApproverCheckError, Approvers},
    org_presets::OrgRuleSetsStore,
};

use super::reconcile_project_presets::ReconcileProjectPresets;

#[derive(Clone)]
pub struct ConfigureOrgRuleSets {
    store: OrgRuleSetsStore,
    reconcile: ReconcileProjectPresets,
    approvers: Approvers,
    events: OrgEvents,
}

enum Save {
    Create,
    Update,
}

impl ConfigureOrgRuleSets {
    pub fn new(
        store: OrgRuleSetsStore,
        reconcile: ReconcileProjectPresets,
        approvers: Approvers,
        events: OrgEvents,
    ) -> Self {
        Self {
            store,
            reconcile,
            approvers,
            events,
        }
    }

    pub async fn create(&self, input: OrgRuleSetInput) -> anyhow::Result<OrgRuleSetRecord> {
        self.save(input, Save::Create).await
    }

    pub async fn update(&self, input: OrgRuleSetInput) -> anyhow::Result<OrgRuleSetRecord> {
        self.save(input, Save::Update).await
    }

    async fn save(
        &self,
        input: OrgRuleSetInput,
        operation: Save,
    ) -> anyhow::Result<OrgRuleSetRecord> {
        self.require_known_approvers(&input).await?;
        let (context, action) = match operation {
            Save::Create => ("create org rule set", "created"),
            Save::Update => ("update org rule set", "updated"),
        };
        let organisation = input.organisation.clone();
        let name = input.name.clone();
        let record = self
            .save_and_reconcile(input, operation)
            .await
            .context(context)?;
        self.emit(organisation, name, action).await;
        Ok(record)
    }

    async fn save_and_reconcile(
        &self,
        input: OrgRuleSetInput,
        operation: Save,
    ) -> anyhow::Result<OrgRuleSetRecord> {
        validate_rule_set_input(&input)?;
        let rule = match operation {
            Save::Create => self.store.create(input).await?,
            Save::Update => self.store.update(input).await?,
        };
        self.reconcile
            .rule_set(&rule.organisation, rule.id)
            .await
            .context("reconcile organisation rule set")
    }

    pub async fn delete(&self, organisation: String, name: String) -> anyhow::Result<()> {
        self.reconcile
            .delete_rule_set(&organisation, &name)
            .await
            .context("delete org rule set")?;
        self.emit(organisation, name, "deleted").await;
        Ok(())
    }

    async fn emit(&self, organisation: String, name: String, action: &'static str) {
        self.events
            .emit(OrgEvent {
                organisation,
                project: String::new(),
                resource_type: "org_rule_set",
                action,
                resource_id: name,
                metadata: Default::default(),
            })
            .await;
    }

    async fn require_known_approvers(
        &self,
        input: &OrgRuleSetInput,
    ) -> Result<(), ApproverCheckError> {
        let mut policy_owners = input
            .policies
            .iter()
            .filter(|rule| rule.policy_type == "approval")
            .map(|rule| {
                serde_json::from_value::<ApprovalConfig>(rule.config.clone())
                    .map(|config| (format!("policy rule '{}'", rule.name), config.approvers))
                    .map_err(|error| ApproverCheckError::Invalid(error.to_string()))
            })
            .collect::<Result<Vec<_>, _>>()?;
        let mut owners: Vec<_> = policy_owners
            .iter_mut()
            .map(|(owner, names)| (std::mem::take(owner), names.as_slice()))
            .collect();
        for rule in &input.release_pipelines {
            owners.extend(of_stages(&rule.stages).into_iter().map(|(stage, names)| {
                (
                    format!("release pipeline rule '{}' {stage}", rule.name),
                    names,
                )
            }));
        }
        self.approvers
            .require_known(&input.organisation, &owners)
            .await
    }
}
