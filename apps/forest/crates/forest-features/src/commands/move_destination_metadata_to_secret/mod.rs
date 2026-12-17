mod grpc;

use anyhow::Context;
use forest_domain::{
    destinations::DestinationCommand, identity::Actor, secret_reference::SecretReference,
};
use forest_infrastructure::{
    ports::{
        destinations::destination_event,
        org_events::OrgEvents,
        secret_refs::{DestinationSecrets, SecretStatus},
    },
    runtime::authorize::Authorizer,
};
use forest_persistence::repositories::{
    actor_labels::ActorLabels,
    destinations::{Destinations, MetadataError},
};
use forest_pipeline::CommandPipeline;

use super::destination_support;

#[derive(Debug, thiserror::Error)]
pub enum MoveMetadataError {
    #[error(transparent)]
    Metadata(#[from] MetadataError),
    #[error(transparent)]
    Secret(#[from] SecretStatus),
    #[error("{0}")]
    Precondition(String),
    #[error(transparent)]
    Replace(anyhow::Error),
}

#[derive(Clone)]
pub struct MoveDestinationMetadataToSecret {
    auth: Authorizer,
    pipeline: CommandPipeline,
    destinations: Destinations,
    secrets: DestinationSecrets,
    actors: ActorLabels,
    events: OrgEvents,
}

impl MoveDestinationMetadataToSecret {
    pub fn new(
        auth: Authorizer,
        pipeline: CommandPipeline,
        destinations: Destinations,
        secrets: DestinationSecrets,
        actors: ActorLabels,
        events: OrgEvents,
    ) -> Self {
        Self {
            auth,
            pipeline,
            destinations,
            secrets,
            actors,
            events,
        }
    }

    pub async fn handle(
        &self,
        actor: &Actor,
        organisation: &str,
        name: &str,
        key: &str,
        secret: &str,
        overwrite: bool,
    ) -> Result<(String, i64), MoveMetadataError> {
        self.secrets.validate_name(secret)?;
        let value = self
            .destinations
            .metadata_value(organisation, name, key)
            .await?;
        check_value(key, &value)?;
        if !overwrite && let Some(existing) = self.secrets.get(organisation, secret).await? {
            return Err(MoveMetadataError::Precondition(format!(
                "secret '{}' already exists (version {}); moving into it would replace its value. \
                 Choose another name, or set overwrite to replace it",
                secret, existing.version
            )));
        }
        let by = self.actors.label(actor).await;
        let version = self.secrets.set(organisation, secret, &value, &by).await?;
        let reference = SecretReference::new(organisation, secret).to_string();
        destination_support::mutate(
            &self.pipeline,
            &self.destinations,
            "move_destination_metadata_to_secret",
            organisation,
            name,
            DestinationCommand::UpdateMetadata {
                metadata: [(key.into(), reference.clone())].into(),
                merge: true,
            },
        )
        .await
        .context("replace the metadata value with its reference")
        .map_err(MoveMetadataError::Replace)?;
        self.events
            .emit(destination_event(
                organisation,
                name,
                "metadata_moved_to_secret",
                [("key".into(), key.into()), ("secret".into(), secret.into())].into(),
            ))
            .await;
        Ok((reference, version))
    }
}

fn check_value(key: &str, value: &str) -> Result<(), MoveMetadataError> {
    if SecretReference::is_reference(value) {
        return Err(MoveMetadataError::Precondition(format!(
            "metadata key '{key}' already holds the reference {value}"
        )));
    }
    if value.is_empty() {
        return Err(MoveMetadataError::Precondition(format!(
            "metadata key '{key}' is empty; there is nothing to move"
        )));
    }
    Ok(())
}
