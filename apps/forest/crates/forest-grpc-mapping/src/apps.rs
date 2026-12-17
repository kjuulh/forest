use chrono::{DateTime, Utc};
use forest_domain::apps::{CreatedAppToken, MAX_APP_TOKEN_LIFETIME};
use forest_grpc_interface::{App, AppToken, CreateAppTokenResponse};
use forest_persistence::repositories::apps::{AppInfo, AppTokenInfo};
use tonic::Status;
use uuid::Uuid;

pub fn app_id(id: &str) -> Result<Uuid, Status> {
    id.parse()
        .map_err(|_| Status::invalid_argument("invalid app_id"))
}

pub fn token_id(id: &str) -> Result<Uuid, Status> {
    id.parse()
        .map_err(|_| Status::invalid_argument("invalid token_id"))
}

pub fn description(description: String) -> Option<String> {
    (!description.is_empty()).then_some(description)
}

pub fn permissions(permissions: &[String]) -> Result<serde_json::Value, Status> {
    serde_json::to_value(permissions).map_err(|e| Status::internal(e.to_string()))
}

pub fn app_not_found() -> Status {
    Status::not_found("app not found")
}

pub fn owner(result: anyhow::Result<Option<Uuid>>) -> Result<Uuid, Status> {
    result
        .map_err(|e| {
            tracing::error!(target: "forest_server::grpc::apps", "authz: {e}");
            Status::internal("lookup failed")
        })?
        // A missing token also used this status; only the lookup itself differs.
        .ok_or_else(app_not_found)
}

/// The legacy `GrpcErrorExt` fallback; its release-specific branches do not apply to apps.
pub fn to_status(e: anyhow::Error) -> Status {
    tracing::error!(target: "forest_server::grpc::artifacts", error = %e, "grpc internal error: {e:#}");
    Status::internal(e.to_string())
}

pub fn app_token_expiry(
    expires_in_seconds: i64,
    issues_assertions: bool,
) -> Result<Option<DateTime<Utc>>, Status> {
    let max = MAX_APP_TOKEN_LIFETIME.as_secs() as i64;
    if issues_assertions && !(1..=max).contains(&expires_in_seconds) {
        return Err(Status::invalid_argument(format!(
            "a token for an app that may issue assertions must expire within {max} seconds"
        )));
    }
    Ok(
        (expires_in_seconds > 0)
            .then(|| Utc::now() + chrono::Duration::seconds(expires_in_seconds)),
    )
}

pub fn to_proto(app: AppInfo) -> App {
    App {
        app_id: app.id.to_string(),
        organisation_id: app.organisation_id.to_string(),
        name: app.name,
        description: app.description.unwrap_or_default(),
        permissions: serde_json::from_value(app.permissions).unwrap_or_default(),
        suspended: app.suspended,
        created_at: Some(datetime_to_timestamp(app.created_at)),
    }
}

pub fn token_to_proto(token: AppTokenInfo) -> AppToken {
    AppToken {
        token_id: token.id.to_string(),
        name: token.name,
        expires_at: token.expires_at.map(datetime_to_timestamp),
        last_used: token.last_used.map(datetime_to_timestamp),
        revoked: token.revoked,
        created_at: Some(datetime_to_timestamp(token.created_at)),
    }
}

pub fn created_token_response(created: CreatedAppToken) -> CreateAppTokenResponse {
    CreateAppTokenResponse {
        token: Some(AppToken {
            token_id: created.token_id.to_string(),
            name: created.name,
            expires_at: created.expires_at.map(datetime_to_timestamp),
            last_used: None,
            revoked: false,
            created_at: Some(datetime_to_timestamp(created.created_at)),
        }),
        raw_token: created.raw_token,
    }
}

fn datetime_to_timestamp(dt: DateTime<Utc>) -> prost_types::Timestamp {
    prost_types::Timestamp {
        seconds: dt.timestamp(),
        nanos: dt.timestamp_subsec_nanos() as i32,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tonic::Code;

    #[test]
    fn mixed_stored_permissions_are_discarded_as_a_whole() {
        let app = AppInfo {
            id: Uuid::nil(),
            organisation_id: Uuid::nil(),
            name: "example".into(),
            description: None,
            permissions: serde_json::json!(["assertions:issue", 42]),
            suspended: false,
            created_at: DateTime::UNIX_EPOCH,
            updated_at: DateTime::UNIX_EPOCH,
        };

        assert!(to_proto(app).permissions.is_empty());
    }

    #[test]
    fn assertion_tokens_require_a_positive_expiry_within_the_limit() {
        let max = MAX_APP_TOKEN_LIFETIME.as_secs() as i64;
        assert!(app_token_expiry(1, true).unwrap().is_some());
        assert!(app_token_expiry(max, true).unwrap().is_some());
        for seconds in [-1, 0, max + 1] {
            assert_eq!(
                app_token_expiry(seconds, true).unwrap_err().code(),
                Code::InvalidArgument
            );
        }
        assert_eq!(app_token_expiry(0, false).unwrap(), None);
        assert!(app_token_expiry(max + 1, false).unwrap().is_some());
    }

    #[test]
    fn an_owner_lookup_failure_is_not_reported_as_a_missing_app() {
        let failure = owner(Err(anyhow::anyhow!("database details"))).unwrap_err();
        assert_eq!(failure.code(), Code::Internal);
        assert_eq!(failure.message(), "lookup failed");

        let missing = owner(Ok(None)).unwrap_err();
        assert_eq!(missing.code(), Code::NotFound);
        assert_eq!(missing.message(), "app not found");
    }
}
