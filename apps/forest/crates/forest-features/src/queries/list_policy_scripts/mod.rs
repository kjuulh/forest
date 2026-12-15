mod grpc;

use forest_infrastructure::runtime::authorize::Authorizer;
use forest_persistence::repositories::policy_scripts::{
    PolicyScriptRecord, PolicyScripts, PolicyScriptsError,
};

#[derive(Clone)]
pub struct ListPolicyScripts {
    scripts: PolicyScripts,
    auth: Authorizer,
}

impl ListPolicyScripts {
    pub fn new(scripts: PolicyScripts, auth: Authorizer) -> Self {
        Self { scripts, auth }
    }

    pub async fn handle(
        &self,
        organisation: &str,
    ) -> Result<Vec<PolicyScriptRecord>, PolicyScriptsError> {
        Ok(self.scripts.list(organisation).await?)
    }
}
