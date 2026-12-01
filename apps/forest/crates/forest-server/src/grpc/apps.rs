use forest_grpc_interface::{app_service_server::AppService, *};
use uuid::Uuid;

use crate::{
    actor::Actor,
    grpc::{artifacts::GrpcErrorExt, authorize},
    services::app_aggregate::AppAggregateServiceState,
    state::State,
};

pub struct AppsServer {
    pub state: State,
}

impl AppsServer {
    async fn issues_assertions(&self, app_id: Uuid) -> Result<bool, tonic::Status> {
        let app = self
            .state
            .app_aggregate_service()
            .get_app(app_id)
            .await
            .to_internal_error()?
            .ok_or_else(|| tonic::Status::not_found("app not found"))?;
        let permissions: Vec<String> = serde_json::from_value(app.permissions).unwrap_or_default();
        Ok(crate::assertions::grants_assertions(&permissions))
    }
}

fn require_user(actor: &Actor) -> Result<Uuid, tonic::Status> {
    match actor {
        Actor::User { user_id } => Ok(*user_id),
        _ => Err(tonic::Status::permission_denied(
            "only users can manage apps",
        )),
    }
}

fn session_marker<T>(request: &tonic::Request<T>) -> bool {
    request
        .extensions()
        .get::<crate::tokens::AppClaims>()
        .is_some()
}

async fn require_admin_session(
    state: &State,
    has_session: bool,
    actor: &Actor,
    org_id: Uuid,
) -> Result<(), tonic::Status> {
    if !has_session {
        return Err(tonic::Status::permission_denied(
            "an app that may issue assertions is managed from a signed-in session, not a token",
        ));
    }
    authorize::require_org_access_by_id(&state.db, actor, org_id, authorize::OrgRole::Admin)
        .await
        .map(|_| ())
}

fn app_token_expiry(
    expires_in_seconds: i64,
    issues_assertions: bool,
) -> Result<Option<chrono::DateTime<chrono::Utc>>, tonic::Status> {
    let max = crate::assertions::MAX_APP_TOKEN_LIFETIME.as_secs() as i64;
    if issues_assertions && !(1..=max).contains(&expires_in_seconds) {
        return Err(tonic::Status::invalid_argument(format!(
            "a token for an app that may issue assertions must expire within {max} seconds"
        )));
    }
    Ok((expires_in_seconds > 0)
        .then(|| chrono::Utc::now() + chrono::Duration::seconds(expires_in_seconds)))
}

#[async_trait::async_trait]
impl AppService for AppsServer {
    async fn create_app(
        &self,
        request: tonic::Request<CreateAppRequest>,
    ) -> Result<tonic::Response<CreateAppResponse>, tonic::Status> {
        let actor = authorize::extract_actor(&request)?;
        let user_id = require_user(&actor)?;
        let has_session = session_marker(&request);
        let req = request.into_inner();

        let org_id: Uuid = req
            .organisation_id
            .parse()
            .map_err(|_| tonic::Status::invalid_argument("invalid organisation_id"))?;

        let _authz = authorize::require_org_access_by_id(
            &self.state.db,
            &actor,
            org_id,
            authorize::OrgRole::Member,
        )
        .await?;
        if crate::assertions::grants_assertions(&req.permissions) {
            require_admin_session(&self.state, has_session, &actor, org_id).await?;
        }

        let permissions = serde_json::to_value(&req.permissions)
            .map_err(|e| tonic::Status::internal(e.to_string()))?;

        let app = self
            .state
            .app_aggregate_service()
            .create_app(
                org_id,
                &req.name,
                if req.description.is_empty() {
                    None
                } else {
                    Some(&req.description)
                },
                &permissions,
                user_id,
            )
            .await
            .to_internal_error()?;

        Ok(tonic::Response::new(CreateAppResponse {
            app: Some(app_to_grpc(app)),
        }))
    }

    async fn get_app(
        &self,
        request: tonic::Request<GetAppRequest>,
    ) -> Result<tonic::Response<GetAppResponse>, tonic::Status> {
        let actor = authorize::extract_actor(&request)?;
        let req = request.into_inner();

        let app_id: Uuid = req
            .app_id
            .parse()
            .map_err(|_| tonic::Status::invalid_argument("invalid app_id"))?;

        let org_id = sqlx::query_scalar!("SELECT organisation_id FROM apps WHERE id = $1", app_id)
            .fetch_optional(&self.state.db)
            .await
            .map_err(|e| {
                tracing::error!("authz: {e}");
                tonic::Status::internal("lookup failed")
            })?
            .ok_or_else(|| tonic::Status::not_found("app not found"))?;

        let _authz = authorize::require_org_access_by_id(
            &self.state.db,
            &actor,
            org_id,
            authorize::OrgRole::Member,
        )
        .await?;

        let app = self
            .state
            .app_aggregate_service()
            .get_app(app_id)
            .await
            .to_internal_error()?
            .ok_or_else(|| tonic::Status::not_found("app not found"))?;

        Ok(tonic::Response::new(GetAppResponse {
            app: Some(app_to_grpc(app)),
        }))
    }

    async fn list_apps(
        &self,
        request: tonic::Request<ListAppsRequest>,
    ) -> Result<tonic::Response<ListAppsResponse>, tonic::Status> {
        let actor = authorize::extract_actor(&request)?;
        let req = request.into_inner();

        let org_id: Uuid = req
            .organisation_id
            .parse()
            .map_err(|_| tonic::Status::invalid_argument("invalid organisation_id"))?;

        let _authz = authorize::require_org_access_by_id(
            &self.state.db,
            &actor,
            org_id,
            authorize::OrgRole::Member,
        )
        .await?;

        let apps = self
            .state
            .app_aggregate_service()
            .list_apps(org_id)
            .await
            .to_internal_error()?;

        Ok(tonic::Response::new(ListAppsResponse {
            apps: apps.into_iter().map(app_to_grpc).collect(),
        }))
    }

    async fn delete_app(
        &self,
        request: tonic::Request<DeleteAppRequest>,
    ) -> Result<tonic::Response<DeleteAppResponse>, tonic::Status> {
        let actor = authorize::extract_actor(&request)?;
        let _user_id = require_user(&actor)?;
        let req = request.into_inner();

        let app_id: Uuid = req
            .app_id
            .parse()
            .map_err(|_| tonic::Status::invalid_argument("invalid app_id"))?;

        let org_id = sqlx::query_scalar!("SELECT organisation_id FROM apps WHERE id = $1", app_id)
            .fetch_optional(&self.state.db)
            .await
            .map_err(|e| {
                tracing::error!("authz: {e}");
                tonic::Status::internal("lookup failed")
            })?
            .ok_or_else(|| tonic::Status::not_found("app not found"))?;

        let _authz = authorize::require_org_access_by_id(
            &self.state.db,
            &actor,
            org_id,
            authorize::OrgRole::Member,
        )
        .await?;

        self.state
            .app_aggregate_service()
            .delete_app(app_id)
            .await
            .to_internal_error()?;

        Ok(tonic::Response::new(DeleteAppResponse {}))
    }

    async fn suspend_app(
        &self,
        request: tonic::Request<SuspendAppRequest>,
    ) -> Result<tonic::Response<SuspendAppResponse>, tonic::Status> {
        let actor = authorize::extract_actor(&request)?;
        let _user_id = require_user(&actor)?;
        let req = request.into_inner();

        let app_id: Uuid = req
            .app_id
            .parse()
            .map_err(|_| tonic::Status::invalid_argument("invalid app_id"))?;

        let org_id = sqlx::query_scalar!("SELECT organisation_id FROM apps WHERE id = $1", app_id)
            .fetch_optional(&self.state.db)
            .await
            .map_err(|e| {
                tracing::error!("authz: {e}");
                tonic::Status::internal("lookup failed")
            })?
            .ok_or_else(|| tonic::Status::not_found("app not found"))?;

        let _authz = authorize::require_org_access_by_id(
            &self.state.db,
            &actor,
            org_id,
            authorize::OrgRole::Member,
        )
        .await?;

        self.state
            .app_aggregate_service()
            .suspend_app(app_id, req.suspended)
            .await
            .to_internal_error()?;

        Ok(tonic::Response::new(SuspendAppResponse {}))
    }

    async fn create_app_token(
        &self,
        request: tonic::Request<CreateAppTokenRequest>,
    ) -> Result<tonic::Response<CreateAppTokenResponse>, tonic::Status> {
        let actor = authorize::extract_actor(&request)?;
        let _user_id = require_user(&actor)?;
        let has_session = session_marker(&request);
        let req = request.into_inner();

        let app_id: Uuid = req
            .app_id
            .parse()
            .map_err(|_| tonic::Status::invalid_argument("invalid app_id"))?;

        let org_id = sqlx::query_scalar!("SELECT organisation_id FROM apps WHERE id = $1", app_id)
            .fetch_optional(&self.state.db)
            .await
            .map_err(|e| {
                tracing::error!("authz: {e}");
                tonic::Status::internal("lookup failed")
            })?
            .ok_or_else(|| tonic::Status::not_found("app not found"))?;

        let _authz = authorize::require_org_access_by_id(
            &self.state.db,
            &actor,
            org_id,
            authorize::OrgRole::Member,
        )
        .await?;

        let issues_assertions = self.issues_assertions(app_id).await?;
        if issues_assertions {
            require_admin_session(&self.state, has_session, &actor, org_id).await?;
        }
        let expires_at = app_token_expiry(req.expires_in_seconds, issues_assertions)?;

        let created = self
            .state
            .app_aggregate_service()
            .create_token(app_id, &req.name, expires_at)
            .await
            .to_internal_error()?;

        Ok(tonic::Response::new(CreateAppTokenResponse {
            token: Some(AppToken {
                token_id: created.token_id.to_string(),
                name: created.name,
                expires_at: created.expires_at.map(datetime_to_timestamp),
                last_used: None,
                revoked: false,
                created_at: Some(datetime_to_timestamp(created.created_at)),
            }),
            raw_token: created.raw_token,
        }))
    }

    async fn list_app_tokens(
        &self,
        request: tonic::Request<ListAppTokensRequest>,
    ) -> Result<tonic::Response<ListAppTokensResponse>, tonic::Status> {
        let actor = authorize::extract_actor(&request)?;
        let req = request.into_inner();

        let app_id: Uuid = req
            .app_id
            .parse()
            .map_err(|_| tonic::Status::invalid_argument("invalid app_id"))?;

        let org_id = sqlx::query_scalar!("SELECT organisation_id FROM apps WHERE id = $1", app_id)
            .fetch_optional(&self.state.db)
            .await
            .map_err(|e| {
                tracing::error!("authz: {e}");
                tonic::Status::internal("lookup failed")
            })?
            .ok_or_else(|| tonic::Status::not_found("app not found"))?;

        let _authz = authorize::require_org_access_by_id(
            &self.state.db,
            &actor,
            org_id,
            authorize::OrgRole::Member,
        )
        .await?;

        let tokens = self
            .state
            .app_aggregate_service()
            .list_tokens(app_id)
            .await
            .to_internal_error()?;

        Ok(tonic::Response::new(ListAppTokensResponse {
            tokens: tokens.into_iter().map(token_to_grpc).collect(),
        }))
    }

    async fn revoke_app_token(
        &self,
        request: tonic::Request<RevokeAppTokenRequest>,
    ) -> Result<tonic::Response<RevokeAppTokenResponse>, tonic::Status> {
        let actor = authorize::extract_actor(&request)?;
        let _user_id = require_user(&actor)?;
        let req = request.into_inner();

        let token_id: Uuid = req
            .token_id
            .parse()
            .map_err(|_| tonic::Status::invalid_argument("invalid token_id"))?;

        let org_id = sqlx::query_scalar!(
            "SELECT a.organisation_id FROM app_tokens t JOIN apps a ON a.id = t.app_id WHERE t.id = $1",
            token_id
        )
        .fetch_optional(&self.state.db)
        .await
        .map_err(|e| {
            tracing::error!("authz: {e}");
            tonic::Status::internal("lookup failed")
        })?
        .ok_or_else(|| tonic::Status::not_found("app not found"))?;

        let _authz = authorize::require_org_access_by_id(
            &self.state.db,
            &actor,
            org_id,
            authorize::OrgRole::Member,
        )
        .await?;

        self.state
            .app_aggregate_service()
            .revoke_token(token_id)
            .await
            .to_internal_error()?;

        Ok(tonic::Response::new(RevokeAppTokenResponse {}))
    }
}

fn app_to_grpc(app: crate::services::apps::AppInfo) -> App {
    let permissions: Vec<String> = serde_json::from_value(app.permissions).unwrap_or_default();
    App {
        app_id: app.id.to_string(),
        organisation_id: app.organisation_id.to_string(),
        name: app.name,
        description: app.description.unwrap_or_default(),
        permissions,
        suspended: app.suspended,
        created_at: Some(datetime_to_timestamp(app.created_at)),
    }
}

fn token_to_grpc(t: crate::services::apps::AppTokenInfo) -> AppToken {
    AppToken {
        token_id: t.id.to_string(),
        name: t.name,
        expires_at: t.expires_at.map(datetime_to_timestamp),
        last_used: t.last_used.map(datetime_to_timestamp),
        revoked: t.revoked,
        created_at: Some(datetime_to_timestamp(t.created_at)),
    }
}

fn datetime_to_timestamp(dt: chrono::DateTime<chrono::Utc>) -> prost_types::Timestamp {
    prost_types::Timestamp {
        seconds: dt.timestamp(),
        nanos: dt.timestamp_subsec_nanos() as i32,
    }
}
