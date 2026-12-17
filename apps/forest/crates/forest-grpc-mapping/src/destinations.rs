use anyhow::Context;
use forest_domain::destinations::{Destination, DestinationType};
use forest_grpc_interface as pb;
use forest_models::destination_wire::{
    destination_to_proto, destination_type_from_proto, destination_type_to_proto,
};
use forest_persistence::repositories::destinations::{DestinationRecord, MetadataError};
use tonic::Status;

use crate::error::GrpcErrorExt;

#[allow(clippy::result_large_err)]
pub fn create_input(req: pb::CreateDestinationRequest) -> Result<Destination, Status> {
    let destination_type = req
        .r#type
        .context("destination type is required")
        .to_internal_error()
        .map(destination_type_from_proto)?;
    Ok(Destination {
        organisation: req.organisation,
        name: req.name,
        environment: req.environment,
        metadata: req.metadata,
        sensitive_keys: req.sensitive_keys,
        destination_type,
    })
}

pub fn listed(destinations: Vec<Destination>) -> pb::GetDestinationsResponse {
    pb::GetDestinationsResponse {
        destinations: destinations.into_iter().map(destination_to_proto).collect(),
    }
}

pub fn types(types: Vec<DestinationType>) -> pb::ListDestinationTypesResponse {
    pb::ListDestinationTypesResponse {
        types: types.into_iter().map(destination_type_to_proto).collect(),
    }
}

#[allow(clippy::result_large_err)]
pub fn lookup(
    result: anyhow::Result<Option<DestinationRecord>>,
) -> Result<Option<DestinationRecord>, Status> {
    result.context("get destination").to_internal_error()
}

pub fn restricted_secret_status(names: &[String]) -> Status {
    Status::permission_denied(format!(
        "secret {} has a use policy, so only an organisation admin may change a \
         destination that refers to it",
        names.join(", ")
    ))
}

pub fn missing_destination() -> Status {
    Status::not_found("destination not found")
}

pub fn metadata_error(error: MetadataError) -> Status {
    match error {
        MetadataError::Lookup(error) => crate::error::legacy_internal_status(error),
        error => Status::not_found(error.to_string()),
    }
}

pub fn created(
    widened_projects: Vec<String>,
    warnings: Vec<String>,
) -> pb::CreateDestinationResponse {
    pb::CreateDestinationResponse {
        widened_projects,
        warnings,
    }
}

pub fn updated(warnings: Vec<String>) -> pb::UpdateDestinationResponse {
    pb::UpdateDestinationResponse { warnings }
}

pub fn revealed(key: String, value: String) -> pb::RevealDestinationMetadataResponse {
    pb::RevealDestinationMetadataResponse { key, value }
}

pub fn moved(
    reference: String,
    secret_version: i64,
) -> pb::MoveDestinationMetadataToSecretResponse {
    pb::MoveDestinationMetadataToSecretResponse {
        reference,
        secret_version,
    }
}
