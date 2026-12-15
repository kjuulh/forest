mod grpc;

use forest_infrastructure::runtime::authorize::Authorizer;
use forest_persistence::repositories::policy_scripts::{
    PolicyScriptRecord, PolicyScriptVersion, PolicyScripts, PolicyScriptsError,
};

#[derive(Clone)]
pub struct GetPolicyScript {
    scripts: PolicyScripts,
    auth: Authorizer,
}

impl GetPolicyScript {
    pub fn new(scripts: PolicyScripts, auth: Authorizer) -> Self {
        Self { scripts, auth }
    }

    /// The policy and the version asked for: the one named, or the current one.
    pub async fn handle(
        &self,
        organisation: &str,
        name: &str,
        version: Option<u32>,
    ) -> Result<(PolicyScriptRecord, PolicyScriptVersion), PolicyScriptsError> {
        let script = self
            .scripts
            .get(organisation, name)
            .await?
            .ok_or_else(|| PolicyScriptsError::missing(name))?;
        let wanted = version.unwrap_or(script.version);
        let version = self
            .scripts
            .version(organisation, name, wanted)
            .await?
            .ok_or_else(|| PolicyScriptsError::missing_version(name, wanted))?;
        Ok((script, version))
    }
}
