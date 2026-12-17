mod grpc;

use super::configure_org_rule_sets::ConfigureOrgRuleSets;
use forest_domain::org_presets::rules::{OrgRuleSetInput, OrgRuleSetRecord};
use forest_infrastructure::runtime::authorize::Authorizer;

#[derive(Clone)]
pub struct UpdateOrgRuleSet {
    rules: ConfigureOrgRuleSets,
    auth: Authorizer,
}

impl UpdateOrgRuleSet {
    pub fn new(rules: ConfigureOrgRuleSets, auth: Authorizer) -> Self {
        Self { rules, auth }
    }

    pub async fn handle(&self, input: OrgRuleSetInput) -> anyhow::Result<OrgRuleSetRecord> {
        self.rules.update(input).await
    }
}
