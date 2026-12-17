use crate::native_credentials::PasswordValidationError;
use crate::services::users::UserServiceError;
use forest_grpc_mapping::error::{database_status, service_status};

pub fn to_status(err: anyhow::Error) -> tonic::Status {
    if let Some(status) = database_status(&err) {
        return status;
    }

    if let Some(pwd_err) = err.downcast_ref::<PasswordValidationError>() {
        return tonic::Status::invalid_argument(pwd_err.to_string());
    }

    if let Some(svc_err) = err.downcast_ref::<UserServiceError>() {
        return match svc_err {
            UserServiceError::LastAuthMethod => {
                tonic::Status::failed_precondition(svc_err.to_string())
            }
        };
    }

    if let Some(oauth_err) = err.downcast_ref::<crate::services::oauth_apps::OAuthAppError>() {
        return tonic::Status::invalid_argument(oauth_err.to_string());
    }

    service_status(err)
}
