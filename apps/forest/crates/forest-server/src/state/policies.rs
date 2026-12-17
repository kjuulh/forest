use forest_features::{
    commands::{
        create_policy::CreatePolicy, delete_policy::DeletePolicy, update_policy::UpdatePolicy,
    },
    queries::list_policies::ListPolicies,
};
use forest_infrastructure::{ports::org_events::OrgEvents, runtime::authorize::Authorizer};
use forest_persistence::repositories::{
    approvers::Approvers,
    policies::{PgPolicies, Policies},
    projects::{PgProjects, Projects},
};
use forest_pipeline::CommandPipeline;

use super::{EventBusOrgEvents, OrgRuleSetsState, State};
use crate::{grpc::authorize::ServerAuthorizer, services::event_bus::EventBusState};

pub(crate) struct PolicyFeatures {
    pub create: CreatePolicy,
    pub update: UpdatePolicy,
    pub delete: DeletePolicy,
    pub list: ListPolicies,
}

pub(crate) trait PolicyFeaturesState {
    fn policy_features(&self) -> PolicyFeatures;
}

impl PolicyFeaturesState for State {
    fn policy_features(&self) -> PolicyFeatures {
        let pipeline = CommandPipeline::new(self.event_store.clone());
        let projects = Projects::new(PgProjects::new(self.db.clone()));
        let policies = Policies::new(PgPolicies::new(self.db.clone()));
        let approvers = Approvers::new(self.db.clone());
        let rules = self.org_rule_sets();
        let events = OrgEvents::new(EventBusOrgEvents(self.event_bus()));
        let auth = Authorizer::new(ServerAuthorizer::new(self.db.clone()));
        PolicyFeatures {
            create: CreatePolicy::new(
                pipeline.clone(),
                projects.clone(),
                policies.clone(),
                approvers.clone(),
                events.clone(),
                auth.clone(),
            ),
            update: UpdatePolicy::new(
                pipeline.clone(),
                projects.clone(),
                policies.clone(),
                approvers,
                rules.clone(),
                events.clone(),
                auth.clone(),
            ),
            delete: DeletePolicy::new(pipeline, projects.clone(), rules, events, auth.clone()),
            list: ListPolicies::new(projects, policies, auth),
        }
    }
}
