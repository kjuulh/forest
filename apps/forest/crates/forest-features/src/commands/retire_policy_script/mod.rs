mod grpc;

use forest_domain::policies::script::{PolicyScriptCommand, stream_id};
use forest_infrastructure::{ports::clock::Clock, runtime::authorize::Authorizer};
use forest_persistence::{
    projections::policy_scripts::PolicyScriptRows,
    repositories::{
        actor_labels::ActorLabels,
        policy_scripts::{PolicyScriptRecord, PolicyScripts, PolicyScriptsError},
    },
};
use forest_pipeline::{CommandPipeline, Outcome, handled};

#[derive(Clone)]
pub struct RetirePolicyScript {
    pipeline: CommandPipeline,
    scripts: PolicyScripts,
    clock: Clock,
    auth: Authorizer,
    actors: ActorLabels,
}

impl RetirePolicyScript {
    pub fn new(
        pipeline: CommandPipeline,
        scripts: PolicyScripts,
        clock: Clock,
        auth: Authorizer,
        actors: ActorLabels,
    ) -> Self {
        Self {
            pipeline,
            scripts,
            clock,
            auth,
            actors,
        }
    }

    pub async fn handle(
        &self,
        organisation: &str,
        name: &str,
        by: &str,
    ) -> Result<PolicyScriptRecord, PolicyScriptsError> {
        let command = PolicyScriptCommand::Retire {
            by: by.to_string(),
            at: self.clock.now(),
        };
        let outcome = self
            .pipeline
            .record_in(
                "retire_policy_script",
                &stream_id(organisation, name),
                None,
                |root| handled(command, root),
                PolicyScriptRows,
            )
            .await?;
        match outcome {
            Outcome::Refused(e) => return Err(PolicyScriptsError::refused(e, name)),
            Outcome::Recorded(_) | Outcome::Unchanged(_) => {}
        }

        // read-after-write: Retire answers with the record it just wrote, read back from the
        // projection; it is listed in docs/architecture/persistence.md's read-after-write inventory.
        self.scripts
            .get(organisation, name)
            .await?
            .ok_or_else(|| PolicyScriptsError::missing(name))
    }
}
