use bytes::Bytes;
use connectrpc::{Response, Router};
use forest_release_intents_proto::forest::v1 as wire;
use http::{Request, StatusCode, header};
use http_body_util::Full;
use tonic::body::Body;
use tower::ServiceExt;
use uuid::Uuid;

use super::*;
use crate::runtime::connect::{ConnectAdapter, ConnectService};

const GET: &str = wire::PROJECTION_SETTINGS_SERVICE_GET_PROJECTION_SETTINGS_SPEC.procedure;
const SET: &str = wire::PROJECTION_SETTINGS_SERVICE_SET_PROJECTION_SETTINGS_SPEC.procedure;

struct Settings;

impl ConnectService for Settings {
    const NAME: &'static str = wire::PROJECTION_SETTINGS_SERVICE_SERVICE_NAME;
}

fn interceptor_adapter() -> ConnectAdapter<Settings> {
    let router = ["GetProjectionSettings", "SetProjectionSettings", "Other"]
        .into_iter()
        .fold(Router::new(), |router, method| {
            router.route(
                Settings::NAME,
                method,
                connectrpc::handler_fn(|_ctx, _req: wire::GetProjectionSettingsRequest| async {
                    Response::ok(wire::GetProjectionSettingsResponse::default())
                }),
            )
        });
    ConnectAdapter::new(
        router,
        PlatformOnly::new(
            &[GET, SET],
            "projection settings require the platform service account",
        ),
    )
}

async fn status(
    service: &ConnectAdapter<Settings>,
    path: &str,
    actor: Option<Actor>,
) -> StatusCode {
    let mut req = Request::post(path)
        .header(header::CONTENT_TYPE, "application/json")
        .header("connect-protocol-version", "1")
        .body(Body::new(Full::new(Bytes::from_static(b"{}"))))
        .unwrap();
    if let Some(actor) = actor {
        req.extensions_mut().insert(actor);
    }
    service.clone().oneshot(req).await.unwrap().status()
}

#[tokio::test]
async fn only_the_platform_service_account_can_get_or_set_projection_settings() {
    let service = interceptor_adapter();
    for path in [GET, SET] {
        assert_eq!(status(&service, path, None).await, StatusCode::UNAUTHORIZED);
        for actor in [
            Actor::User {
                user_id: Uuid::nil(),
            },
            Actor::App {
                app_id: Uuid::nil(),
                organisation_id: Uuid::nil(),
                scopes: None,
            },
            Actor::App {
                app_id: Uuid::nil(),
                organisation_id: Uuid::nil(),
                scopes: Some(vec!["releases:read".into(), "components:publish".into()]),
            },
            Actor::ServiceAccount {
                service_account_id: Uuid::from_u128(1),
            },
        ] {
            assert_eq!(
                status(&service, path, Some(actor)).await,
                StatusCode::FORBIDDEN,
            );
        }
        assert_eq!(
            status(&service, path, Some(platform())).await,
            StatusCode::OK,
        );
    }
}

#[tokio::test]
async fn the_platform_account_does_not_get_implicit_access_to_new_methods() {
    assert_eq!(
        status(
            &interceptor_adapter(),
            "/forest.v1.ProjectionSettingsService/Other",
            Some(platform()),
        )
        .await,
        StatusCode::FORBIDDEN,
    );
}

fn platform() -> Actor {
    Actor::ServiceAccount {
        service_account_id: Uuid::nil(),
    }
}
