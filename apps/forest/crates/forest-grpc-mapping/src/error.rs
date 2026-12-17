use forest_persistence::repositories::{approvers::ApproverCheckError, error::DbError};
use tonic::Status;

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
    Status::internal(err.to_string())
}

pub fn approver_status(error: ApproverCheckError) -> Status {
    match error {
        ApproverCheckError::Invalid(message) => Status::invalid_argument(message),
        ApproverCheckError::Lookup(error) => legacy_internal_status(error),
    }
}
