use std::collections::HashMap;

use forest_domain::{
    destinations::{
        CreateDestinationParams, DestinationAggregate, DestinationCommand, DestinationStatus,
        reject_native_private_inputs, stream_key,
    },
    identity::Actor,
    secret_reference::SecretReference,
};
use forest_grpc_mapping::destinations as wire;
use forest_infrastructure::{
    ports::{
        destinations::DestinationMetadataPolicy,
        secret_refs::{DestinationSecrets, SecretStatus},
    },
    runtime::authorize::Authorizer,
};
use forest_persistence::{
    projections::destinations::DestinationRows, repositories::destinations::Destinations,
};
use forest_pipeline::{CommandPipeline, Outcome, handled};
use uuid::Uuid;

pub(super) async fn create(
    pipeline: &CommandPipeline,
    params: CreateDestinationParams,
) -> anyhow::Result<()> {
    let key = stream_key(&params.organisation, &params.name);
    let projection = DestinationRows::Create {
        sensitive_keys: params.sensitive_keys.clone(),
    };
    committed(
        pipeline
            .record_in(
                "create_destination",
                &key,
                None,
                |root| {
                    handled(
                        DestinationCommand::Create {
                            params,
                            new_id: Uuid::now_v7,
                        },
                        root,
                    )
                },
                projection,
            )
            .await?,
    )
}

pub(super) async fn mutate(
    pipeline: &CommandPipeline,
    destinations: &Destinations,
    action: &'static str,
    organisation: &str,
    name: &str,
    command: DestinationCommand,
) -> anyhow::Result<()> {
    let key = stream_key(organisation, name);
    ensure_stream(pipeline, destinations, organisation, name, &key).await?;

    // Seed and mutation are separate commits; the mutation must read the stream again.
    committed(
        pipeline
            .record_in(
                action,
                &key,
                Some(organisation),
                |root| handled(command, root),
                DestinationRows::by_name(organisation, name),
            )
            .await?,
    )
}

async fn ensure_stream(
    pipeline: &CommandPipeline,
    destinations: &Destinations,
    organisation: &str,
    name: &str,
    key: &str,
) -> anyhow::Result<()> {
    let root = pipeline
        .store()
        .load_or_default::<DestinationAggregate>(key)
        .await?;
    if root.state.status != DestinationStatus::NonExistent {
        return Ok(());
    }
    let Some((destination_id, params)) = destinations.lookup_seed(organisation, name).await? else {
        return Ok(());
    };

    let decision = handled(
        DestinationCommand::Restore {
            params,
            destination_id,
        },
        &root,
    );
    committed(
        pipeline
            .record_loaded_in(
                "seed_destination",
                key,
                Some(organisation),
                root.state,
                root.version,
                decision,
                DestinationRows::Seed,
            )
            .await?,
    )?;
    tracing::info!(
        target: "forest_server::services::destination_aggregate",
        organisation = %organisation,
        destination = %name,
        "seeded event stream for a destination that predates the event store"
    );
    Ok(())
}

fn committed(outcome: Outcome<DestinationAggregate, anyhow::Error>) -> anyhow::Result<()> {
    match outcome {
        Outcome::Recorded(_) | Outcome::Unchanged(_) => Ok(()),
        Outcome::Refused(error) => Err(error),
    }
}

#[allow(clippy::result_large_err)]
pub(super) fn check_references(
    policy: &dyn DestinationMetadataPolicy,
    organisation: &str,
    name: &str,
    metadata: &HashMap<String, String>,
) -> Result<Vec<String>, SecretStatus> {
    reject_native_private_inputs(organisation, name, metadata)
        .map_err(SecretStatus::invalid_argument)?;
    policy
        .validate_references(organisation, metadata)
        .map_err(SecretStatus::invalid_argument)?;
    Ok(policy.raw_credential_warnings(organisation, name, metadata))
}

/// Members can create a destination that matches a secret's use policy. Repointing it at
/// that secret must not let them obtain a value they could not otherwise access.
pub(super) async fn require_admin_for_restricted_secrets(
    secrets: &DestinationSecrets,
    auth: &Authorizer,
    actor: &Actor,
    organisation: &str,
    metadata: &HashMap<String, String>,
) -> Result<(), SecretStatus> {
    let mut restricted = Vec::new();
    for value in metadata.values() {
        let Some(Ok(reference)) = SecretReference::parse(value) else {
            continue;
        };
        if reference.organisation != organisation {
            continue;
        }
        if secrets
            .get(organisation, &reference.name)
            .await?
            .is_some_and(|s| s.restricted)
        {
            restricted.push(reference.name);
        }
    }
    if restricted.is_empty() {
        return Ok(());
    }
    restricted.sort();
    restricted.dedup();
    auth.require_org_admin(actor, organisation)
        .await
        .map_err(|_| wire::restricted_secret_status(&restricted))
}
