mod grpc;

use std::{borrow::Cow, collections::HashMap};

use anyhow::Context;
use forest_domain::{
    destinations::{DestinationCommand, release_project},
    identity::Actor,
};
use forest_grpc_mapping::destinations as wire;
use forest_infrastructure::{
    ports::{
        destinations::{DestinationMetadata, destination_event},
        org_events::OrgEvents,
        secret_refs::{DestinationSecrets, SecretStatus},
    },
    runtime::authorize::Authorizer,
};
use forest_persistence::repositories::destinations::Destinations;
use forest_pipeline::CommandPipeline;

use super::destination_support;

#[derive(Clone)]
pub struct UpdateDestination {
    auth: Authorizer,
    pipeline: CommandPipeline,
    destinations: Destinations,
    metadata: DestinationMetadata,
    secrets: DestinationSecrets,
    events: OrgEvents,
}

impl UpdateDestination {
    pub fn new(
        auth: Authorizer,
        pipeline: CommandPipeline,
        destinations: Destinations,
        metadata: DestinationMetadata,
        secrets: DestinationSecrets,
        events: OrgEvents,
    ) -> Self {
        Self {
            auth,
            pipeline,
            destinations,
            metadata,
            secrets,
            events,
        }
    }

    async fn check_change(
        &self,
        actor: &Actor,
        organisation: &str,
        name: &str,
        overlay: &HashMap<String, String>,
        merge: bool,
        sensitive_keys: Option<&[String]>,
    ) -> Result<(), SecretStatus> {
        let existing = wire::lookup(self.destinations.get_by_name(organisation, name).await)?
            .ok_or_else(wire::missing_destination)?;
        let policy = self.metadata.policy();
        let had_phase_credentials = policy.has_phase_credentials(&existing.metadata);
        let effective = if merge {
            let mut merged = existing.metadata;
            merged.extend(overlay.clone());
            Cow::Owned(merged)
        } else {
            Cow::Borrowed(overlay)
        };
        if had_phase_credentials
            || policy.has_phase_credentials(&effective)
            || effective.contains_key(forest_domain::pr_preview::GITHUB_SOURCE)
            || policy.has_github_modules(&effective)
        {
            self.auth.require_org_admin(actor, organisation).await?;
            release_project(&effective).map_err(SecretStatus::invalid_argument)?;
            policy
                .validate_phase_metadata(
                    organisation,
                    (
                        &existing.type_organisation,
                        &existing.type_name,
                        existing.type_version as usize,
                    ),
                    &effective,
                    sensitive_keys.unwrap_or(&existing.sensitive_keys),
                )
                .map_err(SecretStatus::invalid_argument)?;
        }
        destination_support::require_admin_for_restricted_secrets(
            &self.secrets,
            &self.auth,
            actor,
            organisation,
            &effective,
        )
        .await
    }

    pub async fn handle(
        &self,
        organisation: &str,
        name: &str,
        metadata: Option<(HashMap<String, String>, bool)>,
        sensitive_keys: Option<Vec<String>>,
    ) -> anyhow::Result<()> {
        // Metadata and sensitivity were separate writes: the first can commit even if the second fails.
        if let Some((metadata, merge)) = metadata {
            destination_support::mutate(
                &self.pipeline,
                &self.destinations,
                "update_destination_metadata",
                organisation,
                name,
                DestinationCommand::UpdateMetadata { metadata, merge },
            )
            .await
            .context("update destination")?;
        }
        if let Some(keys) = sensitive_keys {
            destination_support::mutate(
                &self.pipeline,
                &self.destinations,
                "update_destination_sensitive_keys",
                organisation,
                name,
                DestinationCommand::UpdateSensitiveKeys(keys),
            )
            .await
            .context("update destination sensitive keys")?;
        }
        self.events
            .emit(destination_event(
                organisation,
                name,
                "updated",
                Default::default(),
            ))
            .await;
        Ok(())
    }
}
