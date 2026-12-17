use anyhow::Context;
use forest_grpc_interface::{destination_service_server::DestinationService, *};
use tonic::Response;

use forest_grpc_mapping::error::GrpcErrorExt;
use forest_models::destination_wire::{
    destination_to_proto, destination_type_from_proto, destination_type_to_proto,
};

use crate::{
    destination_services::DestinationServicesState,
    grpc::authorize,
    services::{
        destination_aggregate::DestinationAggregateServiceState,
        event_bus::{EventBusState, EventPayload},
        release_registry::ReleaseRegistryState,
    },
    state::State,
};

pub struct DestinationServer {
    pub state: State,
}

/// A use policy names destinations, environments and projects, all of which
/// members can create. So only an admin may change a destination that refers
/// (after the change) to a secret whose policy is non-empty; otherwise a
/// member could name a destination to match the policy, or repoint one that
/// already refers to the secret, and receive its value.
async fn require_admin_for_restricted_secrets(
    state: &State,
    actor: &crate::actor::Actor,
    organisation: &str,
    metadata: &std::collections::HashMap<String, String>,
) -> Result<(), tonic::Status> {
    let mut restricted: Vec<String> = Vec::new();
    for value in metadata.values() {
        let Some(Ok(reference)) = forest_models::SecretReference::parse(value) else {
            continue;
        };
        if reference.organisation != organisation {
            continue;
        }
        let secret = state
            .secret_store
            .get(organisation, &reference.name)
            .await
            .map_err(crate::grpc::secrets::to_status)?;
        if secret.is_some_and(|s| !s.policy.is_empty()) {
            restricted.push(reference.name);
        }
    }
    if restricted.is_empty() {
        return Ok(());
    }
    restricted.sort();
    restricted.dedup();
    authorize::require_org_access(&state.db, actor, organisation, authorize::OrgRole::Admin)
        .await
        .map(|_| ())
        .map_err(|_| {
            tonic::Status::permission_denied(format!(
                "secret {} has a use policy, so only an organisation admin may change a \
                 destination that refers to it",
                restricted.join(", ")
            ))
        })
}

fn release_project(
    metadata: &std::collections::HashMap<String, String>,
) -> Result<Option<uuid::Uuid>, tonic::Status> {
    let Some(value) = metadata.get(crate::services::destination_selector::RELEASE_PROJECT) else {
        return Ok(None);
    };
    uuid::Uuid::parse_str(value)
        .ok()
        .filter(|id| {
            !id.is_nil()
                && id
                    .hyphenated()
                    .encode_lower(&mut uuid::Uuid::encode_buffer())
                    == value.as_str()
        })
        .map(Some)
        .ok_or_else(|| {
            tonic::Status::invalid_argument(
                "forest_release_project_id requires a canonical project UUID",
            )
        })
}

fn reject_native_private_inputs(
    organisation: &str,
    name: &str,
    metadata: &std::collections::HashMap<String, String>,
) -> Result<(), tonic::Status> {
    let private = match (organisation, name) {
        ("understory", "platform-dev") => "linear_agent_oauth_credentials",
        ("understory", "core-prod") => "incident_io_endpoint",
        _ => return Ok(()),
    };
    if metadata.contains_key(private) {
        return Err(tonic::Status::invalid_argument(
            "native_preview_private_input: use the destination's private plan inputs grant",
        ));
    }
    Ok(())
}

#[async_trait::async_trait]
impl DestinationService for DestinationServer {
    async fn create_destination(
        &self,
        request: tonic::Request<CreateDestinationRequest>,
    ) -> std::result::Result<tonic::Response<CreateDestinationResponse>, tonic::Status> {
        let actor = authorize::extract_actor(&request)?;
        let req = request.into_inner();
        let _authz = authorize::require_org_access(
            &self.state.db,
            &actor,
            &req.organisation,
            authorize::OrgRole::Member,
        )
        .await?;

        tracing::debug!(
            organisation = %req.organisation,
            name = %req.name,
            environment = %req.environment,
            metadata_keys = ?req.metadata.keys().collect::<Vec<_>>(),
            sensitive_keys = ?req.sensitive_keys,
            "create destination"
        );

        reject_native_private_inputs(&req.organisation, &req.name, &req.metadata)?;
        crate::secret_refs::validate_metadata(&req.organisation, &req.metadata)
            .map_err(tonic::Status::invalid_argument)?;
        let warnings = crate::secret_refs::raw_credential_warnings(
            &req.organisation,
            &req.name,
            &req.metadata,
        );
        require_admin_for_restricted_secrets(&self.state, &actor, &req.organisation, &req.metadata)
            .await?;

        let owner = release_project(&req.metadata)?;
        let dest_type = destination_type_from_proto(
            req.r#type
                .context("destination type is required")
                .to_internal_error()?,
        );

        let dest_services = self.state.destination_services();
        let dest_svc = dest_services
            .get_destination(&dest_type.organisation, &dest_type.name, dest_type.version)
            .context("failed to find destination implementation")
            .to_internal_error()?;

        crate::secret_refs::validate_phase_metadata(
            &req.organisation,
            (&dest_type.organisation, &dest_type.name, dest_type.version),
            &req.metadata,
            &req.sensitive_keys,
        )
        .map_err(tonic::Status::invalid_argument)?;
        if crate::secret_refs::has_phase_credentials(&req.metadata) {
            authorize::require_org_access(
                &self.state.db,
                &actor,
                &req.organisation,
                authorize::OrgRole::Admin,
            )
            .await?;
        }

        dest_svc
            .validate_metadata(&req.metadata)
            .await
            .context("invalid destination metadata")
            .to_internal_error()?;

        self.state
            .destination_aggregate_service()
            .create_destination(
                &req.organisation,
                &req.name,
                &req.environment,
                req.metadata,
                req.sensitive_keys,
                &dest_type.organisation,
                &dest_type.name,
                dest_type.version as u32,
            )
            .await
            .context("create destination")
            .to_internal_error()?;

        self.state
            .event_bus()
            .emit(EventPayload {
                organisation: req.organisation.clone(),
                project: String::new(),
                resource_type: "destination",
                action: "created",
                resource_id: req.name.clone(),
                metadata: [("environment".into(), req.environment.clone())].into(),
            })
            .await;

        let widened_projects = match crate::services::destination_selector::projects_widened_by(
            &self.state.db,
            &req.organisation,
            &req.environment,
            &dest_type.qualified(),
            owner,
        )
        .await
        {
            Ok(projects) => projects,
            Err(e) => {
                tracing::warn!("could not work out which projects this destination widens: {e:#}");
                Vec::new()
            }
        };

        Ok(Response::new(CreateDestinationResponse {
            widened_projects,
            warnings,
        }))
    }

    async fn update_destination(
        &self,
        request: tonic::Request<UpdateDestinationRequest>,
    ) -> std::result::Result<tonic::Response<UpdateDestinationResponse>, tonic::Status> {
        let actor = authorize::extract_actor(&request)?;
        let req = request.into_inner();
        if req.organisation.is_empty() {
            return Err(tonic::Status::invalid_argument("organisation is required"));
        }
        let _authz = authorize::require_org_access(
            &self.state.db,
            &actor,
            &req.organisation,
            authorize::OrgRole::Member,
        )
        .await?;

        reject_native_private_inputs(&req.organisation, &req.name, &req.metadata)?;
        crate::secret_refs::validate_metadata(&req.organisation, &req.metadata)
            .map_err(tonic::Status::invalid_argument)?;
        let warnings = crate::secret_refs::raw_credential_warnings(
            &req.organisation,
            &req.name,
            &req.metadata,
        );
        release_project(&req.metadata)?;
        let changes_metadata = !(req.merge_metadata && req.metadata.is_empty());
        if changes_metadata || req.set_sensitive_keys {
            let existing = self
                .state
                .destination_aggregate_service()
                .get_by_name(&req.organisation, &req.name)
                .await
                .context("get destination")
                .to_internal_error()?
                .ok_or_else(|| tonic::Status::not_found("destination not found"))?;
            let had_phase_credentials =
                crate::secret_refs::has_phase_credentials(&existing.metadata);
            let effective = if req.merge_metadata {
                let mut merged = existing.metadata;
                merged.extend(req.metadata.clone());
                merged
            } else {
                req.metadata.clone()
            };
            if had_phase_credentials
                || crate::secret_refs::has_phase_credentials(&effective)
                || effective.contains_key(forest_domain::pr_preview::GITHUB_SOURCE)
                || effective.contains_key(crate::secret_refs::GITHUB_MODULES)
            {
                authorize::require_org_access(
                    &self.state.db,
                    &actor,
                    &req.organisation,
                    authorize::OrgRole::Admin,
                )
                .await?;
                release_project(&effective)?;
                crate::secret_refs::validate_phase_metadata(
                    &req.organisation,
                    (
                        &existing.type_organisation,
                        &existing.type_name,
                        existing.type_version as usize,
                    ),
                    &effective,
                    if req.set_sensitive_keys {
                        &req.sensitive_keys
                    } else {
                        &existing.sensitive_keys
                    },
                )
                .map_err(tonic::Status::invalid_argument)?;
            }
            require_admin_for_restricted_secrets(
                &self.state,
                &actor,
                &req.organisation,
                &effective,
            )
            .await?;
        }

        if changes_metadata {
            self.state
                .destination_aggregate_service()
                .update_metadata(
                    &req.organisation,
                    &req.name,
                    req.metadata,
                    req.merge_metadata,
                )
                .await
                .context("update destination")
                .to_internal_error()?;
        }

        if req.set_sensitive_keys {
            self.state
                .destination_aggregate_service()
                .update_sensitive_keys(&req.organisation, &req.name, req.sensitive_keys)
                .await
                .context("update destination sensitive keys")
                .to_internal_error()?;
        }

        self.state
            .event_bus()
            .emit(EventPayload {
                organisation: req.organisation.clone(),
                project: String::new(),
                resource_type: "destination",
                action: "updated",
                resource_id: req.name.clone(),
                metadata: Default::default(),
            })
            .await;

        Ok(Response::new(UpdateDestinationResponse { warnings }))
    }

    async fn delete_destination(
        &self,
        request: tonic::Request<DeleteDestinationRequest>,
    ) -> std::result::Result<tonic::Response<DeleteDestinationResponse>, tonic::Status> {
        let actor = authorize::extract_actor(&request)?;
        let req = request.into_inner();
        if req.organisation.is_empty() {
            return Err(tonic::Status::invalid_argument("organisation is required"));
        }
        let _authz = authorize::require_org_access(
            &self.state.db,
            &actor,
            &req.organisation,
            authorize::OrgRole::Member,
        )
        .await?;

        if let Some(existing) = self
            .state
            .destination_aggregate_service()
            .get_by_name(&req.organisation, &req.name)
            .await
            .context("get destination")
            .to_internal_error()?
            && crate::secret_refs::has_phase_credentials(&existing.metadata)
        {
            authorize::require_org_access(
                &self.state.db,
                &actor,
                &req.organisation,
                authorize::OrgRole::Admin,
            )
            .await?;
        }

        self.state
            .destination_aggregate_service()
            .delete_destination(&req.organisation, &req.name)
            .await
            .context("delete destination")
            .to_internal_error()?;

        self.state
            .event_bus()
            .emit(EventPayload {
                organisation: req.organisation.clone(),
                project: String::new(),
                resource_type: "destination",
                action: "deleted",
                resource_id: req.name.clone(),
                metadata: Default::default(),
            })
            .await;

        Ok(Response::new(DeleteDestinationResponse {}))
    }

    async fn list_destination_types(
        &self,
        _request: tonic::Request<ListDestinationTypesRequest>,
    ) -> std::result::Result<tonic::Response<ListDestinationTypesResponse>, tonic::Status> {
        let dest_services = self.state.destination_services();
        let types = dest_services
            .list_types()
            .into_iter()
            .map(destination_type_to_proto)
            .collect();

        Ok(Response::new(ListDestinationTypesResponse { types }))
    }

    async fn reveal_destination_metadata(
        &self,
        request: tonic::Request<RevealDestinationMetadataRequest>,
    ) -> std::result::Result<tonic::Response<RevealDestinationMetadataResponse>, tonic::Status>
    {
        let actor = authorize::extract_actor(&request)?;
        let req = request.into_inner();
        if req.organisation.is_empty() {
            return Err(tonic::Status::invalid_argument("organisation is required"));
        }
        if req.key.is_empty() {
            return Err(tonic::Status::invalid_argument("key is required"));
        }
        let _authz = authorize::require_org_access(
            &self.state.db,
            &actor,
            &req.organisation,
            authorize::OrgRole::Member,
        )
        .await?;

        let record = self
            .state
            .destination_aggregate_service()
            .get_by_name(&req.organisation, &req.name)
            .await
            .context("get destination")
            .to_internal_error()?
            .ok_or_else(|| tonic::Status::not_found("destination not found"))?;

        let value = record.metadata.get(&req.key).ok_or_else(|| {
            tonic::Status::not_found(format!("destination has no metadata key '{}'", req.key))
        })?;

        self.state
            .event_bus()
            .emit(EventPayload {
                organisation: req.organisation.clone(),
                project: String::new(),
                resource_type: "destination",
                action: "metadata_revealed",
                resource_id: req.name.clone(),
                metadata: [("key".into(), req.key.clone())].into(),
            })
            .await;

        tracing::info!(
            organisation = %req.organisation,
            destination = %req.name,
            key = %req.key,
            "destination metadata revealed"
        );

        Ok(Response::new(RevealDestinationMetadataResponse {
            key: req.key,
            value: value.clone(),
        }))
    }

    async fn move_destination_metadata_to_secret(
        &self,
        request: tonic::Request<MoveDestinationMetadataToSecretRequest>,
    ) -> std::result::Result<tonic::Response<MoveDestinationMetadataToSecretResponse>, tonic::Status>
    {
        let actor = authorize::extract_actor(&request)?;
        let req = request.into_inner();
        if req.organisation.is_empty() || req.name.is_empty() || req.key.is_empty() {
            return Err(tonic::Status::invalid_argument(
                "organisation, destination name and key are required",
            ));
        }
        let _authz = authorize::require_org_access(
            &self.state.db,
            &actor,
            &req.organisation,
            authorize::OrgRole::Admin,
        )
        .await?;
        crate::secrets::validate_name(&req.secret).map_err(crate::grpc::secrets::to_status)?;

        let destinations = self.state.destination_aggregate_service();
        let record = destinations
            .get_by_name(&req.organisation, &req.name)
            .await
            .context("get destination")
            .to_internal_error()?
            .ok_or_else(|| tonic::Status::not_found("destination not found"))?;

        let value = record.metadata.get(&req.key).ok_or_else(|| {
            tonic::Status::not_found(format!("destination has no metadata key '{}'", req.key))
        })?;
        if forest_models::SecretReference::is_reference(value) {
            return Err(tonic::Status::failed_precondition(format!(
                "metadata key '{}' already holds the reference {value}",
                req.key
            )));
        }
        if value.is_empty() {
            return Err(tonic::Status::failed_precondition(format!(
                "metadata key '{}' is empty; there is nothing to move",
                req.key
            )));
        }

        if !req.overwrite
            && let Some(existing) = self
                .state
                .secret_store
                .get(&req.organisation, &req.secret)
                .await
                .map_err(crate::grpc::secrets::to_status)?
        {
            return Err(tonic::Status::failed_precondition(format!(
                "secret '{}' already exists (version {}); moving into it would replace its value. \
                 Choose another name, or set overwrite to replace it",
                req.secret, existing.version
            )));
        }

        let by = crate::grpc::secrets::actor_label(&self.state.db, &actor).await;
        let secret = self
            .state
            .secret_store
            .set(&req.organisation, &req.secret, value, &by)
            .await
            .map_err(crate::grpc::secrets::to_status)?;

        let reference =
            forest_models::SecretReference::new(&req.organisation, &req.secret).to_string();
        destinations
            .update_metadata(
                &req.organisation,
                &req.name,
                [(req.key.clone(), reference.clone())].into(),
                true,
            )
            .await
            .context("replace the metadata value with its reference")
            .to_internal_error()?;

        self.state
            .event_bus()
            .emit(EventPayload {
                organisation: req.organisation.clone(),
                project: String::new(),
                resource_type: "destination",
                action: "metadata_moved_to_secret",
                resource_id: req.name.clone(),
                metadata: [
                    ("key".into(), req.key.clone()),
                    ("secret".into(), req.secret.clone()),
                ]
                .into(),
            })
            .await;

        Ok(Response::new(MoveDestinationMetadataToSecretResponse {
            reference,
            secret_version: secret.version,
        }))
    }

    async fn get_destinations(
        &self,
        request: tonic::Request<GetDestinationsRequest>,
    ) -> std::result::Result<tonic::Response<GetDestinationsResponse>, tonic::Status> {
        tracing::debug!("get destinations");
        let actor = authorize::extract_actor(&request)?;
        let req = request.into_inner();
        let _authz = authorize::require_org_access(
            &self.state.db,
            &actor,
            &req.organisation,
            authorize::OrgRole::Member,
        )
        .await?;

        let mut destinations = self
            .state
            .release_registry()
            .get_destinations(&req.organisation)
            .await
            .context("failed to find destinations")
            .to_internal_error()?;

        let dest_services = self.state.destination_services();
        for dest in &mut destinations {
            let t = &dest.destination_type;
            if let Some(svc) = dest_services.get_destination(&t.organisation, &t.name, t.version) {
                dest.destination_type.fields = svc.metadata_schema();
            }
        }

        Ok(Response::new(GetDestinationsResponse {
            destinations: destinations.into_iter().map(destination_to_proto).collect(),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::reject_native_private_inputs;

    #[test]
    fn native_private_inputs_are_rejected_before_destination_metadata_write() {
        for (destination, key) in [
            ("platform-dev", "linear_agent_oauth_credentials"),
            ("core-prod", "incident_io_endpoint"),
        ] {
            let metadata = [(key.into(), "private-value".into())].into();
            let error =
                reject_native_private_inputs("understory", destination, &metadata).unwrap_err();
            assert_eq!(error.code(), tonic::Code::InvalidArgument);
            assert!(!error.message().contains("private-value"));
            reject_native_private_inputs("another-org", destination, &metadata).unwrap();
            reject_native_private_inputs("understory", "ordinary-route", &metadata).unwrap();
            reject_native_private_inputs(
                "understory",
                destination,
                &[("aws_account_id".into(), "123456789012".into())].into(),
            )
            .unwrap();
        }
    }
}
