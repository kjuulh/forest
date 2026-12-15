//! The organisation rule sets a project inherits resources from, as far as a write needs them: a
//! resource a person edited stops being a rule set's, and a project's set is materialised again.
//! The adapter is the server's `OrgRuleSetRegistry`.

use std::sync::Arc;

use uuid::Uuid;

#[async_trait::async_trait]
pub trait OrgRuleSetsPort: Send + Sync {
    /// Unbind a resource from the rule set that materialised it, so a later reconciliation does not
    /// overwrite what a person chose.
    async fn detach(&self, resource_type: &str, resource_id: Uuid) -> anyhow::Result<()>;

    /// Materialise every rule set that selects this project.
    async fn reconcile_project(&self, organisation: &str, project: &str) -> anyhow::Result<()>;
}

#[derive(Clone)]
pub struct OrgRuleSets(Arc<dyn OrgRuleSetsPort>);

impl OrgRuleSets {
    pub fn new(port: impl OrgRuleSetsPort + 'static) -> Self {
        Self(Arc::new(port))
    }

    pub async fn detach(&self, resource_type: &str, resource_id: Uuid) -> anyhow::Result<()> {
        self.0.detach(resource_type, resource_id).await
    }

    pub async fn reconcile_project(&self, organisation: &str, project: &str) -> anyhow::Result<()> {
        self.0.reconcile_project(organisation, project).await
    }
}
