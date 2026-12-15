use forest_features::commands::{
    configure_org_rule_sets::ConfigureOrgRuleSets,
    reconcile_project_presets::ReconcileProjectPresets,
};
use forest_persistence::repositories::org_presets::OrgRuleSetsStore;
use forest_pipeline::CommandPipeline;

use crate::State;

pub trait OrgRuleSetRegistryState {
    fn org_rule_set_registry(&self) -> ConfigureOrgRuleSets;
}

impl OrgRuleSetRegistryState for State {
    fn org_rule_set_registry(&self) -> ConfigureOrgRuleSets {
        ConfigureOrgRuleSets::new(
            OrgRuleSetsStore::new(self.db.clone()),
            ReconcileProjectPresets::new(CommandPipeline::new(self.event_store.clone())),
        )
    }
}
