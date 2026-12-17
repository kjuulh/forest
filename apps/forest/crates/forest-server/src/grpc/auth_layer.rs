use std::{
    pin::Pin,
    task::{Context, Poll},
};

use connectrpc::{ConnectError, ErrorCode};
use forest_infrastructure::runtime::authorize::SCOPE_COMPONENTS_PUBLISH;
use forest_release_intents_proto::forest::v1::{
    GITHUB_PR_OBSERVATION_SERVICE_SERVICE_NAME, PROJECTION_SETTINGS_SERVICE_SERVICE_NAME,
};
use sha2::Digest;
use tonic::body::Body;
use tower::{Layer, Service};

use crate::{
    actor::Actor,
    services::oauth_apps::{OAuthAppServiceState, SCOPE_RELEASES_READ},
    state::State,
    tokens::{AccessToken, TokenServiceState},
};

async fn resolve_personal_access_token(
    db: &sqlx::PgPool,
    raw_token: &str,
) -> anyhow::Result<Option<Actor>> {
    let token_hash = sha2::Sha256::digest(raw_token.as_bytes()).to_vec();

    let row = sqlx::query!(
        r#"
        SELECT id, user_id
        FROM personal_access_tokens
        WHERE token_hash = $1
          AND (expires_at IS NULL OR expires_at > now())
        "#,
        &token_hash
    )
    .fetch_optional(db)
    .await?;

    let Some(row) = row else {
        return Ok(None);
    };

    sqlx::query!(
        "UPDATE personal_access_tokens SET last_used = now() WHERE id = $1",
        row.id
    )
    .execute(db)
    .await
    .ok();

    Ok(Some(Actor::User {
        user_id: row.user_id,
    }))
}

async fn resolve_app_token(db: &sqlx::PgPool, raw_token: &str) -> anyhow::Result<Option<Actor>> {
    let token_hash = sha2::Sha256::digest(raw_token.as_bytes()).to_vec();

    let row = sqlx::query!(
        r#"
        SELECT at.app_id, a.organisation_id
        FROM app_tokens at
        JOIN apps a ON at.app_id = a.id
        WHERE at.token_hash = $1
          AND at.revoked = false
          AND a.suspended = false
          AND (at.expires_at IS NULL OR at.expires_at > now())
        "#,
        &token_hash
    )
    .fetch_optional(db)
    .await?;

    let Some(row) = row else {
        return Ok(None);
    };

    sqlx::query!(
        "UPDATE app_tokens SET last_used = now() WHERE token_hash = $1",
        &token_hash
    )
    .execute(db)
    .await
    .ok();

    Ok(Some(Actor::App {
        app_id: row.app_id,
        organisation_id: row.organisation_id,
        scopes: None,
    }))
}

const SCOPED_METHODS: &[(&str, &[&str])] = &[
    (
        SCOPE_COMPONENTS_PUBLISH,
        &[
            "/forest.v1.RegistryService/",
            "/forest.v1.ReleaseService/CreateProject",
            "/forest.v1.ReleaseService/UpdateProject",
        ],
    ),
    (
        SCOPE_RELEASES_READ,
        &[
            "/forest.v1.ReleaseService/GetProjects",
            "/forest.v1.ReleaseService/GetProject",
            "/forest.v1.ReleaseService/GetArtifactsByProject",
            "/forest.v1.ReleaseService/GetArtifactBySlug",
            "/forest.v1.ReleaseService/GetDestinationStates",
            "/forest.v1.ReleaseService/GetReleaseIntentStates",
            "/forest.v1.ReleaseIntentService/GetReleaseIntent",
            "/forest.v1.ReleaseIntentService/ListReleaseIntents",
            "/forest.v1.ReleaseIntentService/WatchReleaseIntent",
            "/forest.v1.DestinationService/GetDestinations",
            "/forest.v1.EnvironmentService/ListEnvironments",
            "/forest.v1.ReleasePipelineService/ListReleasePipelines",
            "/forest.v1.PolicyService/GetExternalApprovalState",
            "/forest.v1.ApprovalService/GetApproval",
            "/forest.v1.ApprovalService/ListApprovals",
        ],
    ),
];

pub(crate) fn scoped_token_permits(path: &str, scopes: &[String]) -> bool {
    SCOPED_METHODS.iter().any(|(scope, methods)| {
        scopes.iter().any(|s| s == scope)
            && methods.iter().any(|m| {
                if m.ends_with('/') {
                    path.starts_with(m)
                } else {
                    path == *m
                }
            })
    })
}

fn resolve_service_account_token(expected_hash: Option<&[u8]>, raw_token: &str) -> Option<Actor> {
    let expected = expected_hash?;
    let incoming = sha2::Sha256::digest(raw_token.as_bytes());
    if constant_time_eq(incoming.as_slice(), expected) {
        Some(Actor::ServiceAccount {
            service_account_id: uuid::Uuid::nil(),
        })
    } else {
        None
    }
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter()
        .zip(b.iter())
        .fold(0u8, |acc, (x, y)| acc | (x ^ y))
        == 0
}

#[derive(Clone)]
pub struct AuthMiddlewareLayer {
    state: State,
}

impl AuthMiddlewareLayer {
    pub fn new(state: State) -> Self {
        Self { state }
    }
}

impl<S> Layer<S> for AuthMiddlewareLayer {
    type Service = AuthMiddleware<S>;

    fn layer(&self, service: S) -> Self::Service {
        AuthMiddleware {
            inner: service,
            state: self.state.clone(),
        }
    }
}

#[derive(Clone)]
pub struct AuthMiddleware<S> {
    inner: S,
    state: State,
}

type BoxFuture<'a, T> = Pin<Box<dyn std::future::Future<Output = T> + Send + 'a>>;

#[derive(Clone, Copy, PartialEq, Eq)]
enum AuthMode {
    Required,
    Optional,
    None,
}

fn auth_mode(path: &str) -> AuthMode {
    let none = [
        "/forest.v1.UsersService/Register",
        "/forest.v1.UsersService/Login",
        "/forest.v1.UsersService/RefreshToken",
        "/forest.v1.UsersService/VerifyLoginMfa",
        "/forest.v1.UsersService/InitiateDeviceLogin",
        "/forest.v1.UsersService/PollDeviceLogin",
        "/forest.v1.UsersService/GetAssertionKeys",
        "/forest.v1.StatusService/",
        "/forest.v1.RunnerService/RegisterRunner",
        "/forest.v1.RunnerService/GetReleaseFiles",
        "/forest.v1.RunnerService/PushLogs",
        "/forest.v1.RunnerService/GetSpecFiles",
        "/forest.v1.RunnerService/GetReleaseAnnotation",
        "/forest.v1.RunnerService/GetProjectInfo",
        "/forest.v1.RunnerService/CompleteRelease",
        "/grpc.health.v1.Health/",
        "/forest.v1.RegistryService/SearchPublicComponents",
        "/forest.v1.RegistryService/GetPublicComponentDetail",
        "/forest.v1.RegistryService/GetPublicComponentManifest",
    ];
    let optional = [
        "/forest.v1.RegistryService/SearchComponents",
        "/forest.v1.RegistryService/GetComponentDetail",
    ];
    if none.iter().any(|p| path.starts_with(p)) {
        AuthMode::None
    } else if optional.iter().any(|p| path.starts_with(p)) {
        AuthMode::Optional
    } else {
        AuthMode::Required
    }
}

fn auth_failure(
    req: &http::Request<impl Sized>,
    code: ErrorCode,
    message: &str,
) -> http::Response<Body> {
    if matches!(
        req.uri().path().split('/').nth(1),
        Some(GITHUB_PR_OBSERVATION_SERVICE_SERVICE_NAME | PROJECTION_SETTINGS_SERVICE_SERVICE_NAME)
    ) {
        return ConnectError::new(code, message)
            .into_http_response(req.headers())
            .map(Body::new);
    }

    let mut response = http::Response::new(Body::default());
    response.headers_mut().insert(
        "grpc-status",
        http::HeaderValue::from(code.grpc_code() as u16),
    );
    response.headers_mut().insert(
        "content-type",
        http::HeaderValue::from_static("application/grpc"),
    );
    if let Ok(msg) = http::HeaderValue::from_str(message) {
        response.headers_mut().insert("grpc-message", msg);
    }
    response
}

impl<S, ReqBody> Service<http::Request<ReqBody>> for AuthMiddleware<S>
where
    S: Service<http::Request<ReqBody>, Response = http::Response<Body>> + Clone + Send + 'static,
    S::Future: Send + 'static,
    S::Error: Send + 'static,
    ReqBody: Send + 'static,
{
    type Response = S::Response;
    type Error = S::Error;
    type Future = BoxFuture<'static, Result<Self::Response, Self::Error>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, mut req: http::Request<ReqBody>) -> Self::Future {
        let clone = self.inner.clone();
        let mut inner = std::mem::replace(&mut self.inner, clone);
        let state = self.state.clone();

        Box::pin(async move {
            let path = req.uri().path().to_owned();
            let mode = auth_mode(&path);

            if mode == AuthMode::None {
                return inner.call(req).await;
            }

            let token = match req
                .headers()
                .get(http::header::AUTHORIZATION)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.strip_prefix("Bearer "))
            {
                Some(t) => t.to_owned(),
                None => {
                    if mode == AuthMode::Optional {
                        return inner.call(req).await;
                    }
                    tracing::warn!(path = %path, "missing authorization token");
                    return Ok(auth_failure(
                        &req,
                        ErrorCode::Unauthenticated,
                        "missing authorization token",
                    ));
                }
            };

            let access_token = AccessToken::new_from(&token);
            if let Ok(access_token) = access_token
                && let Ok(claims) = state.tokens().verify_access_token(&access_token)
            {
                let user_id: uuid::Uuid = match claims.user_id.parse() {
                    Ok(id) => id,
                    Err(_) => {
                        return Ok(auth_failure(
                            &req,
                            ErrorCode::Unauthenticated,
                            "invalid user_id in token",
                        ));
                    }
                };
                let actor = Actor::User { user_id };
                req.extensions_mut().insert(actor);
                req.extensions_mut().insert(claims);
                return inner.call(req).await;
            }

            if let Some(actor) = resolve_service_account_token(
                state.config.service_account_token_hash.as_deref(),
                &token,
            ) {
                req.extensions_mut().insert(actor);
                return inner.call(req).await;
            }

            match resolve_personal_access_token(&state.db, &token).await {
                Ok(Some(actor)) => {
                    req.extensions_mut().insert(actor);
                    return inner.call(req).await;
                }
                Ok(None) => {}
                Err(e) => {
                    tracing::warn!(path = %path, error = %e, "PAT lookup failed");
                }
            }

            match resolve_app_token(&state.db, &token).await {
                Ok(Some(actor)) => {
                    req.extensions_mut().insert(actor);
                    return inner.call(req).await;
                }
                Ok(None) => {}
                Err(e) => {
                    tracing::warn!(path = %path, error = %e, "app token lookup failed");
                }
            }

            match state
                .oauth_app_service()
                .introspect_client_token(&token)
                .await
            {
                Ok(Some(principal)) => {
                    if !scoped_token_permits(&path, &principal.scopes) {
                        tracing::warn!(path = %path, app_id = %principal.app_id, "client token's scopes do not cover this method");
                        return Ok(auth_failure(
                            &req,
                            ErrorCode::PermissionDenied,
                            "token's scopes do not cover this method",
                        ));
                    }
                    req.extensions_mut().insert(Actor::App {
                        app_id: principal.app_id,
                        organisation_id: principal.organisation_id,
                        scopes: Some(principal.scopes),
                    });
                    inner.call(req).await
                }
                Ok(None) => {
                    if mode == AuthMode::Optional {
                        return inner.call(req).await;
                    }
                    tracing::warn!(path = %path, "token verification failed: no matching user, app, client, or service account token");
                    Ok(auth_failure(
                        &req,
                        ErrorCode::Unauthenticated,
                        "token verification failed",
                    ))
                }
                Err(e) => {
                    tracing::warn!(path = %path, error = %e, "client token lookup failed");
                    Ok(auth_failure(
                        &req,
                        ErrorCode::Unauthenticated,
                        "token verification failed",
                    ))
                }
            }
        })
    }
}

#[cfg(test)]
#[tokio::test]
async fn github_pr_observation_and_projection_auth_failures_follow_the_wire_protocol() {
    use forest_release_intents_proto::forest::v1::{
        GITHUB_PR_OBSERVATION_SERVICE_RECORD_GITHUB_PR_OBSERVATION_SPEC as RECORD,
        PROJECTION_SETTINGS_SERVICE_GET_PROJECTION_SETTINGS_SPEC as GET,
    };
    use http_body_util::BodyExt as _;

    for path in [GET.procedure, RECORD.procedure] {
        assert!(auth_mode(path) == AuthMode::Required);
        for (code, status) in [
            (ErrorCode::Unauthenticated, http::StatusCode::UNAUTHORIZED),
            (ErrorCode::PermissionDenied, http::StatusCode::FORBIDDEN),
        ] {
            let native = http::Request::builder()
                .uri(path)
                .header(http::header::CONTENT_TYPE, "application/json")
                .header("connect-protocol-version", "1")
                .body(())
                .unwrap();
            let response = auth_failure(&native, code, "credential refused");
            assert_eq!(response.status(), status);
            assert_eq!(
                response.headers()[http::header::CONTENT_TYPE],
                "application/json",
            );
            let body = response.into_body().collect().await.unwrap().to_bytes();
            let error: serde_json::Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(error["code"], code.as_str());

            let grpc = http::Request::builder()
                .uri(path)
                .header(http::header::CONTENT_TYPE, "application/grpc")
                .body(())
                .unwrap();
            let response = auth_failure(&grpc, code, "credential refused");
            assert_eq!(response.status(), http::StatusCode::OK);
            assert_eq!(
                response.headers()["grpc-status"],
                code.grpc_code().to_string(),
            );
        }
    }
}

#[cfg(test)]
mod scoped_token_tests {
    use super::scoped_token_permits;

    fn scopes(s: &[&str]) -> Vec<String> {
        s.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn the_publish_grant_reaches_the_registry_and_project_upsert() {
        let s = scopes(&["components:publish"]);
        for path in [
            "/forest.v1.RegistryService/BeginUpload",
            "/forest.v1.RegistryService/UploadBinary",
            "/forest.v1.RegistryService/PublishManifest",
            "/forest.v1.RegistryService/CommitUpload",
            "/forest.v1.RegistryService/AbortUpload",
            "/forest.v1.ReleaseService/CreateProject",
            "/forest.v1.ReleaseService/UpdateProject",
        ] {
            assert!(scoped_token_permits(path, &s), "{path} should be allowed");
        }
    }

    #[test]
    fn the_publish_grant_reaches_nothing_else() {
        let s = scopes(&["components:publish"]);
        for path in [
            "/forest.v1.ReleaseService/CreateReleaseIntent",
            "/forest.v1.ReleaseService/CreateProjectTrigger",
            "/forest.v1.DestinationService/CreateDestination",
            "/forest.v1.OrganisationService/AddMember",
            "/forest.v1.OAuthAppsService/CreateOAuthApp",
            "/forest.v1.RegistryServiceX/BeginUpload",
        ] {
            assert!(!scoped_token_permits(path, &s), "{path} should be refused");
        }
    }

    const RELEASES_READ_METHODS: &[&str] = &[
        "/forest.v1.ReleaseService/GetProjects",
        "/forest.v1.ReleaseService/GetProject",
        "/forest.v1.ReleaseService/GetArtifactsByProject",
        "/forest.v1.ReleaseService/GetArtifactBySlug",
        "/forest.v1.ReleaseService/GetDestinationStates",
        "/forest.v1.ReleaseService/GetReleaseIntentStates",
        "/forest.v1.ReleaseIntentService/GetReleaseIntent",
        "/forest.v1.ReleaseIntentService/ListReleaseIntents",
        "/forest.v1.ReleaseIntentService/WatchReleaseIntent",
        "/forest.v1.DestinationService/GetDestinations",
        "/forest.v1.EnvironmentService/ListEnvironments",
        "/forest.v1.ReleasePipelineService/ListReleasePipelines",
        "/forest.v1.PolicyService/GetExternalApprovalState",
        "/forest.v1.ApprovalService/GetApproval",
        "/forest.v1.ApprovalService/ListApprovals",
    ];

    #[test]
    fn the_releases_read_grant_reaches_the_release_reads() {
        let s = scopes(&["releases:read"]);
        for path in RELEASES_READ_METHODS {
            assert!(scoped_token_permits(path, &s), "{path} should be allowed");
        }
    }

    #[test]
    fn the_releases_read_grant_reaches_exactly_its_list() {
        let s = scopes(&["releases:read"]);
        let mut granted: Vec<&str> = super::SCOPED_METHODS
            .iter()
            .filter(|(scope, _)| *scope == "releases:read")
            .flat_map(|(_, methods)| methods.iter().copied())
            .collect();
        granted.sort_unstable();
        let mut expected = RELEASES_READ_METHODS.to_vec();
        expected.sort_unstable();
        assert_eq!(granted, expected);
        assert!(
            granted.iter().all(|m| !m.ends_with('/')),
            "releases:read must map exact methods: client tokens pass Admin checks in their own org, so a service prefix would also grant Release, ApprovePlanStage and AnnotateRelease"
        );
        assert!(!scoped_token_permits("/forest.v1.ReleaseService/", &s));
    }

    #[test]
    fn the_releases_read_grant_reaches_no_write_or_secret() {
        let s = scopes(&["releases:read"]);
        for path in [
            "/forest.v1.ReleaseService/Release",
            "/forest.v1.ReleaseService/AnnotateRelease",
            "/forest.v1.ReleaseService/ApprovePlanStage",
            "/forest.v1.ReleaseService/RejectPlanStage",
            "/forest.v1.ReleaseService/CreateProject",
            "/forest.v1.ReleaseService/UpdateProject",
            "/forest.v1.ReleaseService/CheckDrift",
            "/forest.v1.ReleaseService/GetPlanOutput",
            "/forest.v1.ReleaseService/GetOrganisations",
            "/forest.v1.ReleaseService/WaitRelease",
            "/forest.v1.DestinationService/CreateDestination",
            "/forest.v1.DestinationService/UpdateDestination",
            "/forest.v1.DestinationService/DeleteDestination",
            "/forest.v1.DestinationService/RevealDestinationMetadata",
            "/forest.v1.DestinationService/MoveDestinationMetadataToSecret",
            "/forest.v1.EnvironmentService/CreateEnvironment",
            "/forest.v1.ReleasePipelineService/CreateReleasePipeline",
            "/forest.v1.PolicyService/ExternalApproveRelease",
            "/forest.v1.PolicyService/ExternalRejectRelease",
            "/forest.v1.ArtifactService/GetArtifactSpec",
            "/forest.v1.ArtifactService/GetArtifactFiles",
            "/forest.v1.RegistryService/BeginUpload",
            "/forest.v1.OAuthAppsService/UpdateOAuthApp",
            "/forest.v1.ReleaseService/GetProjectsX",
        ] {
            assert!(!scoped_token_permits(path, &s), "{path} should be refused");
        }
    }

    #[test]
    fn a_scope_without_methods_grants_no_method() {
        let s = scopes(&["directory:read", "openid", "profile", "email"]);
        assert!(!scoped_token_permits(
            "/forest.v1.RegistryService/BeginUpload",
            &s
        ));
        assert!(!scoped_token_permits(
            "/forest.v1.ReleaseService/CreateProject",
            &s
        ));
    }

    #[test]
    fn the_resource_server_scopes_grant_no_forest_method() {
        let s = scopes(&["tokens:introspect", "datagateway:apply", "datagateway:read"]);
        for path in [
            "/forest.v1.OAuthAppService/IntrospectClientToken",
            "/forest.v1.RegistryService/BeginUpload",
            "/forest.v1.ReleaseService/CreateProject",
            "/forest.v1.ReleaseService/CreateRelease",
        ] {
            assert!(!scoped_token_permits(path, &s), "{path} should be refused");
        }
    }

    #[test]
    fn no_scopes_grant_no_method() {
        assert!(!scoped_token_permits(
            "/forest.v1.RegistryService/BeginUpload",
            &[]
        ));
    }
}
