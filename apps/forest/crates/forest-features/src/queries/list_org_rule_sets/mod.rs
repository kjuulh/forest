mod grpc;

use anyhow::Context;
use forest_domain::org_presets::rules::OrgRuleSetRecord;
use forest_infrastructure::runtime::authorize::Authorizer;
use forest_persistence::repositories::org_presets::OrgRuleSetsStore;

#[derive(Clone)]
pub struct ListOrgRuleSets {
    rules: OrgRuleSetsStore,
    auth: Authorizer,
}

impl ListOrgRuleSets {
    pub fn new(rules: OrgRuleSetsStore, auth: Authorizer) -> Self {
        Self { rules, auth }
    }

    pub async fn handle(&self, organisation: &str) -> anyhow::Result<Vec<OrgRuleSetRecord>> {
        self.rules
            .list(organisation)
            .await
            .context("list org rule sets")
    }
}
