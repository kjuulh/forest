mod grpc;

use forest_domain::policies::script::{PolicyScriptCommand, stream_id};
use forest_infrastructure::{ports::clock::Clock, runtime::authorize::Authorizer};
use forest_persistence::{
    projections::policy_scripts::PolicyScriptRows,
    repositories::{
        actor_labels::ActorLabels, organisations::Organisations, policy_scripts::PolicyScriptsError,
    },
};
use forest_pipeline::{CommandPipeline, Outcome, handled};

/// What a publish left standing: the version now current, and whether this call recorded it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Published {
    pub version: u32,
    pub hash: String,
    pub published: bool,
}

#[derive(Clone)]
pub struct PublishPolicyScript {
    pipeline: CommandPipeline,
    organisations: Organisations,
    clock: Clock,
    auth: Authorizer,
    actors: ActorLabels,
}

impl PublishPolicyScript {
    pub fn new(
        pipeline: CommandPipeline,
        organisations: Organisations,
        clock: Clock,
        auth: Authorizer,
        actors: ActorLabels,
    ) -> Self {
        Self {
            pipeline,
            organisations,
            clock,
            auth,
            actors,
        }
    }

    pub async fn handle(
        &self,
        organisation: &str,
        name: &str,
        script: &str,
        by: &str,
    ) -> Result<Published, PolicyScriptsError> {
        self.organisations.ensure(organisation).await?;
        let command = PolicyScriptCommand::Publish {
            organisation: organisation.to_string(),
            name: name.to_string(),
            script: script.to_string(),
            by: by.to_string(),
            at: self.clock.now(),
        };
        let outcome = self
            .pipeline
            .record_in(
                "publish_policy_script",
                &stream_id(organisation, name),
                None,
                |root| handled(command, root),
                PolicyScriptRows,
            )
            .await?;

        Ok(match outcome {
            Outcome::Recorded(state) => Published {
                version: state.version,
                hash: state.hash,
                published: true,
            },
            Outcome::Unchanged(state) => Published {
                version: state.version,
                hash: state.hash,
                published: false,
            },
            Outcome::Refused(e) => return Err(PolicyScriptsError::refused(e, name)),
        })
    }
}
