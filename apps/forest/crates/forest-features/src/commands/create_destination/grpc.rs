use anyhow::Context;
use forest_domain::destinations::release_project;
use forest_grpc_interface as pb;
use forest_grpc_mapping::{destinations as wire, error::GrpcErrorExt};
use tonic::{Request, Response, Status};

use super::CreateDestination;
use crate::commands::destination_support;

impl CreateDestination {
    pub async fn grpc(
        &self,
        request: Request<pb::CreateDestinationRequest>,
    ) -> Result<Response<pb::CreateDestinationResponse>, Status> {
        let actor = self.auth.actor(request.extensions())?;
        let req = request.into_inner();
        self.auth
            .require_org_member(&actor, &req.organisation)
            .await?;

        tracing::debug!(
            target: "forest_server::grpc::destinations",
            organisation = %req.organisation,
            name = %req.name,
            environment = %req.environment,
            metadata_keys = ?req.metadata.keys().collect::<Vec<_>>(),
            sensitive_keys = ?req.sensitive_keys,
            "create destination"
        );
        let policy = self.metadata.policy();
        let warnings = destination_support::check_references(
            policy,
            &req.organisation,
            &req.name,
            &req.metadata,
        )?;
        destination_support::require_admin_for_restricted_secrets(
            &self.secrets,
            &self.auth,
            &actor,
            &req.organisation,
            &req.metadata,
        )
        .await?;
        let owner = release_project(&req.metadata).map_err(Status::invalid_argument)?;
        let destination = wire::create_input(req)?;
        let destination_type = &destination.destination_type;
        let kind = (
            &*destination_type.organisation,
            &*destination_type.name,
            destination_type.version,
        );
        let implementation = self
            .runtime
            .implementation(kind.0, kind.1, kind.2)
            .context("failed to find destination implementation")
            .to_internal_error()?;
        policy
            .validate_phase_metadata(
                &destination.organisation,
                kind,
                &destination.metadata,
                &destination.sensitive_keys,
            )
            .map_err(Status::invalid_argument)?;
        if policy.has_phase_credentials(&destination.metadata) {
            self.auth
                .require_org_admin(&actor, &destination.organisation)
                .await?;
        }
        implementation
            .validate_metadata(&destination.metadata)
            .await
            .context("invalid destination metadata")
            .to_internal_error()?;
        let widened_projects = self
            .handle(destination, owner)
            .await
            .context("create destination")
            .to_internal_error()?;
        Ok(Response::new(wire::created(widened_projects, warnings)))
    }
}

#[cfg(test)]
mod tests {
    use forest_domain::destinations::reject_native_private_inputs;
    use tonic::Status;

    #[test]
    fn native_private_inputs_are_rejected_before_destination_metadata_write() {
        for (destination, key) in [
            ("platform-dev", "linear_agent_oauth_credentials"),
            ("core-prod", "incident_io_endpoint"),
        ] {
            let metadata = [(key.into(), "private-value".into())].into();
            let error = reject_native_private_inputs("understory", destination, &metadata)
                .map_err(Status::invalid_argument)
                .unwrap_err();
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
