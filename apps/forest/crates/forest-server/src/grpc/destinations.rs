use anyhow::Context;
use forest_grpc_interface::{destination_service_server::DestinationService, *};
use tonic::Response;

use crate::{
    destination_connection as connection,
    destination_services::DestinationServicesState,
    grpc::{artifacts::GrpcErrorExt, authorize},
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

        // Never log the request wholesale: `req.metadata` carries credentials.
        // Key names are enough to debug a create.
        tracing::debug!(
            organisation = %req.organisation,
            name = %req.name,
            environment = %req.environment,
            metadata_keys = ?req.metadata.keys().collect::<Vec<_>>(),
            sensitive_keys = ?req.sensitive_keys,
            "create destination"
        );

        crate::secret_refs::validate_metadata(&req.organisation, &req.metadata)
            .map_err(tonic::Status::invalid_argument)?;
        let warnings = crate::secret_refs::raw_credential_warnings(
            &req.organisation,
            &req.name,
            &req.metadata,
        );
        require_admin_for_restricted_secrets(&self.state, &actor, &req.organisation, &req.metadata)
            .await?;

        let dest_type: forest_models::DestinationType = req
            .r#type
            .context("destination type is required")
            .to_internal_error()?
            .into();

        let dest_services = self.state.destination_services();
        let dest_svc = dest_services
            .get_destination(&dest_type.organisation, &dest_type.name, dest_type.version)
            .context("failed to find destination implementation")
            .to_internal_error()?;

        let target = connection::Target::new(&req.organisation, &req.name, &req.environment);
        let mut sensitive_keys = req.sensitive_keys;
        sensitive_keys.extend(
            connection::validate_and_sensitive_keys(
                &self.state.secret_store,
                dest_svc,
                &target,
                &req.metadata,
            )
            .await
            .to_internal_error()?,
        );
        sensitive_keys.sort_unstable();
        sensitive_keys.dedup();

        self.state
            .destination_aggregate_service()
            .create_destination(
                &req.organisation,
                &req.name,
                &req.environment,
                req.metadata,
                sensitive_keys,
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

        // After the create, so a failure here cannot cost the destination. And
        // advisory: a query error is logged and reported as "none known"
        // rather than failing a create that has already happened.
        let widened_projects = match crate::services::destination_selector::projects_widened_by(
            &self.state.db,
            &req.organisation,
            &req.environment,
            &dest_type.qualified(),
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

        crate::secret_refs::validate_metadata(&req.organisation, &req.metadata)
            .map_err(tonic::Status::invalid_argument)?;
        let warnings = crate::secret_refs::raw_credential_warnings(
            &req.organisation,
            &req.name,
            &req.metadata,
        );
        let changes_metadata = !(req.merge_metadata && req.metadata.is_empty());
        let record = self
            .state
            .destination_aggregate_service()
            .get_by_name(&req.organisation, &req.name)
            .await
            .context("get destination")
            .to_internal_error()?
            .ok_or_else(|| tonic::Status::not_found("destination not found"))?;
        let mut updated_metadata = if req.merge_metadata {
            record.metadata.clone()
        } else {
            Default::default()
        };
        updated_metadata.extend(req.metadata.clone());
        if changes_metadata || req.set_sensitive_keys {
            require_admin_for_restricted_secrets(
                &self.state,
                &actor,
                &req.organisation,
                &updated_metadata,
            )
            .await?;
        }
        let dest_services = self.state.destination_services();
        let dest_svc = dest_services
            .get_destination(
                &record.type_organisation,
                &record.type_name,
                record.type_version as usize,
            )
            .context("failed to find destination implementation")
            .to_internal_error()?;
        let target =
            connection::Target::new(&record.organisation, &record.name, &record.environment);
        let declared = connection::validate_and_sensitive_keys(
            &self.state.secret_store,
            dest_svc,
            &target,
            &updated_metadata,
        )
        .await
        .to_internal_error()?;
        let mut sensitive_keys = if req.set_sensitive_keys {
            req.sensitive_keys
        } else {
            record.sensitive_keys.clone()
        };
        sensitive_keys.extend(declared);
        sensitive_keys.sort_unstable();
        sensitive_keys.dedup();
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

        // Provider-declared credentials cannot be unmarked by a caller.
        if sensitive_keys != record.sensitive_keys {
            self.state
                .destination_aggregate_service()
                .update_sensitive_keys(&req.organisation, &req.name, sensitive_keys)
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
            .map(Into::into)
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
        let _authz =
            authorize::require_operator_access(&self.state.db, &actor, &req.organisation).await?;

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

        // One key per call, and the key name is recorded — pulling a
        // credential leaves a trail. The value never enters the audit event.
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

        // The projection stores only the type's coordinates, so join the live
        // type registry to recover each field schema. Without this the
        // `sensitive` flags are invisible here and type-declared credentials
        // would be serialised in full.
        let dest_services = self.state.destination_services();
        for dest in &mut destinations {
            let t = &dest.destination_type;
            if let Some(svc) = dest_services.get_destination(&t.organisation, &t.name, t.version) {
                dest.destination_type.fields = svc.metadata_schema();
                let target =
                    connection::Target::new(&dest.organisation, &dest.name, &dest.environment);
                match tokio::time::timeout(
                    std::time::Duration::from_secs(5),
                    connection::sensitive_keys(
                        &self.state.secret_store,
                        svc,
                        &target,
                        &dest.metadata,
                    ),
                )
                .await
                {
                    Ok(Ok(keys)) => dest.sensitive_keys.extend(keys),
                    _ => {
                        // An unreachable provider must not turn its credentials
                        // into ordinary visible metadata.
                        dest.sensitive_keys.extend(dest.metadata.keys().cloned());
                    }
                }
            } else {
                dest.sensitive_keys.extend(dest.metadata.keys().cloned());
            }
        }

        // The `Destination -> proto` conversion is what drops sensitive values;
        // see `forest_models::Destination::partition_metadata`.
        Ok(Response::new(GetDestinationsResponse {
            destinations: destinations.into_iter().map(|n| n.into()).collect(),
        }))
    }
}
