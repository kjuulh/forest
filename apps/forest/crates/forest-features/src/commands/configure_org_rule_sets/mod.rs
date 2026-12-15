use anyhow::Context;
use forest_domain::org_presets::rules::{
    OrgRuleSetInput, OrgRuleSetRecord, validate_rule_set_input,
};
use forest_persistence::repositories::org_presets::OrgRuleSetsStore;
use uuid::Uuid;

use super::reconcile_project_presets::ReconcileProjectPresets;

#[derive(Clone)]
pub struct ConfigureOrgRuleSets {
    store: OrgRuleSetsStore,
    reconcile: ReconcileProjectPresets,
}

impl ConfigureOrgRuleSets {
    pub fn new(store: OrgRuleSetsStore, reconcile: ReconcileProjectPresets) -> Self {
        Self { store, reconcile }
    }

    pub async fn create(&self, input: OrgRuleSetInput) -> anyhow::Result<OrgRuleSetRecord> {
        validate_rule_set_input(&input)?;
        let rule = self.store.create(input).await?;
        self.reconcile
            .rule_set(&rule.organisation, rule.id)
            .await
            .context("reconcile organisation rule set")
    }

    pub async fn update(&self, input: OrgRuleSetInput) -> anyhow::Result<OrgRuleSetRecord> {
        validate_rule_set_input(&input)?;
        let rule = self.store.update(input).await?;
        self.reconcile
            .rule_set(&rule.organisation, rule.id)
            .await
            .context("reconcile organisation rule set")
    }

    pub async fn delete(&self, organisation: &str, name: &str) -> anyhow::Result<()> {
        self.reconcile.delete_rule_set(organisation, name).await
    }

    pub async fn list(&self, organisation: &str) -> anyhow::Result<Vec<OrgRuleSetRecord>> {
        self.store.list(organisation).await
    }

    pub async fn reconcile_project(&self, organisation: &str, project: &str) -> anyhow::Result<()> {
        self.reconcile.handle(organisation, project).await
    }

    pub async fn detach(&self, kind: &str, id: Uuid) -> anyhow::Result<()> {
        self.store.detach(kind, id).await
    }
}
