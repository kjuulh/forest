use forest_features::{
    commands::{
        configure_org_rule_sets::ConfigureOrgRuleSets, create_org_rule_set::CreateOrgRuleSet,
        delete_org_rule_set::DeleteOrgRuleSet, reconcile_project_presets::ReconcileProjectPresets,
        update_org_rule_set::UpdateOrgRuleSet,
    },
    queries::list_org_rule_sets::ListOrgRuleSets,
};
use forest_infrastructure::{
    ports::{
        org_events::OrgEvents,
        org_rule_sets::{OrgRuleSets, OrgRuleSetsPort},
    },
    runtime::authorize::Authorizer,
};
use forest_persistence::repositories::{approvers::Approvers, org_presets::OrgRuleSetsStore};
use forest_pipeline::CommandPipeline;
use uuid::Uuid;

use super::{EventBusOrgEvents, State};
use crate::{grpc::authorize::ServerAuthorizer, services::event_bus::EventBusState};

pub(crate) struct OrgRuleFeatures {
    pub create: CreateOrgRuleSet,
    pub update: UpdateOrgRuleSet,
    pub delete: DeleteOrgRuleSet,
    pub list: ListOrgRuleSets,
}

pub(crate) trait OrgRuleFeaturesState {
    fn org_rule_features(&self) -> OrgRuleFeatures;
}

impl OrgRuleFeaturesState for State {
    fn org_rule_features(&self) -> OrgRuleFeatures {
        let store = OrgRuleSetsStore::new(self.db.clone());
        let configure = ConfigureOrgRuleSets::new(
            store.clone(),
            ReconcileProjectPresets::new(CommandPipeline::new(self.event_store.clone())),
            Approvers::new(self.db.clone()),
            OrgEvents::new(EventBusOrgEvents(self.event_bus())),
        );
        let auth = Authorizer::new(ServerAuthorizer::new(self.db.clone()));
        OrgRuleFeatures {
            create: CreateOrgRuleSet::new(configure.clone(), auth.clone()),
            update: UpdateOrgRuleSet::new(configure.clone(), auth.clone()),
            delete: DeleteOrgRuleSet::new(configure, auth.clone()),
            list: ListOrgRuleSets::new(store, auth),
        }
    }
}

pub(crate) trait OrgRuleSetsState {
    fn org_rule_sets(&self) -> OrgRuleSets;
}

impl OrgRuleSetsState for State {
    fn org_rule_sets(&self) -> OrgRuleSets {
        OrgRuleSets::new(OrgRuleSetBindings {
            store: OrgRuleSetsStore::new(self.db.clone()),
            reconcile: ReconcileProjectPresets::new(CommandPipeline::new(self.event_store.clone())),
        })
    }
}

struct OrgRuleSetBindings {
    store: OrgRuleSetsStore,
    reconcile: ReconcileProjectPresets,
}

#[async_trait::async_trait]
impl OrgRuleSetsPort for OrgRuleSetBindings {
    async fn detach(&self, resource_type: &str, resource_id: Uuid) -> anyhow::Result<()> {
        self.store.detach(resource_type, resource_id).await
    }

    async fn reconcile_project(&self, organisation: &str, project: &str) -> anyhow::Result<()> {
        self.reconcile.handle(organisation, project).await
    }
}
