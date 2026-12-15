//! The policy-script features, built from `State`.
//!
//! Only a `State` impl touches `State`: the gRPC impl asks for the feature group and nothing else
//! knows what it holds.

use forest_features::{
    GetPolicyScript, ListPolicyScripts, PublishPolicyScript, RetirePolicyScript,
};
use forest_infrastructure::{ports::clock::Clock, runtime::authorize::Authorizer};
use forest_persistence::repositories::{
    actor_labels::{ActorLabels, PgActorLabels},
    organisations::{Organisations, PgOrganisations},
    policy_scripts::{PgPolicyScripts, PolicyScripts},
};
use forest_pipeline::CommandPipeline;

use super::State;
use crate::grpc::authorize::ServerAuthorizer;

/// The four handlers, as the gRPC impl and the acceptance tests hold them.
#[derive(Clone)]
pub struct PolicyScriptFeatures {
    pub publish: PublishPolicyScript,
    pub retire: RetirePolicyScript,
    pub list: ListPolicyScripts,
    pub get: GetPolicyScript,
}

pub trait PolicyScriptFeaturesState {
    fn policy_script_features(&self) -> PolicyScriptFeatures;
}

impl PolicyScriptFeaturesState for State {
    fn policy_script_features(&self) -> PolicyScriptFeatures {
        let auth = Authorizer::new(ServerAuthorizer::new(self.db.clone()));
        let scripts = PolicyScripts::new(PgPolicyScripts::new(self.db.clone()));
        let actors = ActorLabels::new(PgActorLabels::new(self.db.clone()));
        let pipeline = CommandPipeline::new(self.event_store.clone());
        PolicyScriptFeatures {
            publish: PublishPolicyScript::new(
                pipeline.clone(),
                Organisations::new(PgOrganisations::new(self.db.clone())),
                Clock::system(),
                auth.clone(),
                actors.clone(),
            ),
            retire: RetirePolicyScript::new(
                pipeline,
                scripts.clone(),
                Clock::system(),
                auth.clone(),
                actors,
            ),
            list: ListPolicyScripts::new(scripts.clone(), auth.clone()),
            get: GetPolicyScript::new(scripts, auth),
        }
    }
}
