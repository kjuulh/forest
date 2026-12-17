mod grpc;

use super::configure_org_rule_sets::ConfigureOrgRuleSets;
use forest_infrastructure::runtime::authorize::Authorizer;

#[derive(Clone)]
pub struct DeleteOrgRuleSet {
    rules: ConfigureOrgRuleSets,
    auth: Authorizer,
}

impl DeleteOrgRuleSet {
    pub fn new(rules: ConfigureOrgRuleSets, auth: Authorizer) -> Self {
        Self { rules, auth }
    }

    pub async fn handle(&self, organisation: String, name: String) -> anyhow::Result<()> {
        self.rules.delete(organisation, name).await
    }
}
