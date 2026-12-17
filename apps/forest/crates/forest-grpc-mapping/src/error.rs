use forest_persistence::repositories::{approvers::ApproverCheckError, error::DbError};
use tonic::Status;

pub trait GrpcErrorExt<T> {
    #[allow(clippy::result_large_err)]
    fn to_internal_error(self) -> Result<T, tonic::Status>;
}

impl<T> GrpcErrorExt<T> for anyhow::Result<T> {
    fn to_internal_error(self) -> Result<T, tonic::Status> {
        self.map_err(|e| {
            if let Some(refused) = e.downcast_ref::<forest_domain::direct_route::ReleaseRefused>() {
                return tonic::Status::failed_precondition(refused.to_string());
            }
            if let Some(not_found) = e
                .chain()
                .find_map(|c| c.downcast_ref::<forest_domain::direct_route::ReleaseNotFound>())
            {
                tracing::debug!(target: "forest_server::grpc::artifacts", "grpc not found: {e:#}");
                return tonic::Status::not_found(not_found.to_string());
            }
            legacy_internal_status(e)
        })
    }
}

pub fn database_status(err: &anyhow::Error) -> Option<Status> {
    Some(match err.downcast_ref::<DbError>()? {
        DbError::AlreadyExists(msg) => Status::already_exists(msg.as_str()),
        DbError::ReferenceNotFound(msg) => Status::not_found(msg.as_str()),
        DbError::ConstraintViolation(msg) => Status::invalid_argument(msg.as_str()),
        DbError::Other(_) => {
            tracing::warn!(target: "forest_server::grpc::error", "database error: {err:#}");
            Status::internal("internal error")
        }
    })
}

pub fn service_status(err: anyhow::Error) -> Status {
    tracing::warn!(target: "forest_server::grpc::error", "service error: {err:#}");
    Status::internal("internal error")
}

// Existing RPCs expose the outer error message instead of the generic service error.
pub fn legacy_internal_status(err: anyhow::Error) -> Status {
    tracing::error!(target: "forest_server::grpc::artifacts", error = %err, "grpc internal error: {err:#}");
    internal_message_status(err)
}

pub fn internal_message_status(err: impl std::fmt::Display) -> Status {
    Status::internal(err.to_string())
}

pub fn approver_status(error: ApproverCheckError) -> Status {
    match error {
        ApproverCheckError::Invalid(message) => Status::invalid_argument(message),
        ApproverCheckError::Lookup(error) => legacy_internal_status(error),
    }
}
