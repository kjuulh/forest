use std::{net::SocketAddr, sync::Arc};

use forest_grpc_interface::{
    app_service_server::AppServiceServer, approval_service_server::ApprovalServiceServer,
    artifact_service_server::ArtifactServiceServer,
    destination_service_server::DestinationServiceServer,
    environment_service_server::EnvironmentServiceServer, event_service_server::EventServiceServer,
    event_sink_service_server::EventSinkServiceServer,
    event_subscription_service_server::EventSubscriptionServiceServer,
    notification_service_server::NotificationServiceServer,
    o_auth_apps_service_server::OAuthAppsServiceServer,
    org_rule_set_service_server::OrgRuleSetServiceServer,
    organisation_service_server::OrganisationServiceServer,
    policy_script_service_server::PolicyScriptServiceServer,
    policy_service_server::PolicyServiceServer, registry_service_server::RegistryServiceServer,
    release_health_service_server::ReleaseHealthServiceServer,
    release_pipeline_service_server::ReleasePipelineServiceServer,
    release_service_server::ReleaseServiceServer, runner_service_server::RunnerServiceServer,
    secret_service_server::SecretServiceServer, signal_service_server::SignalServiceServer,
    status_service_server::StatusServiceServer,
    terraform_state_service_server::TerraformStateServiceServer,
    trigger_service_server::TriggerServiceServer, users_service_server::UsersServiceServer,
};
use notmad::MadError;
use organisations::OrganisationsServer;
use registry::RegistryServer;
use status::StatusServer;
use tokio_util::sync::CancellationToken;

use connectrpc::{Encodable, RequestContext, Router, ServiceRequest, ServiceResult};
use forest_features::{
    UpdateProject,
    commands::{
        reconcile_project_presets::ReconcileProjectPresets,
        record_github_pr_observation::{
            AUTH as GITHUB_PR_OBSERVATION_AUTH, RecordGithubPrObservation,
        },
    },
};
use forest_infrastructure::runtime::{
    authorize::Authorizer,
    connect::{ConnectAdapter, ConnectService},
};
use forest_pipeline::CommandPipeline;
use forest_release_intents_proto::forest::v1 as connect_wire;

use crate::queries::get_release_intent::ReleaseIntentQueryState;
use crate::services::{
    policy::PolicyRegistryState, release_registry::ReleaseRegistryState, users::UserServiceState,
};
use crate::state::{
    AppFeaturesState, ApprovalFeaturesState, ArtifactFeaturesState, DestinationsState,
    EnvironmentFeaturesState, EventFeaturesState, EventSinkFeaturesState,
    EventSubscriptionFeaturesState, NotificationFeaturesState, NotificationsState,
    OrgRuleFeaturesState, OrganisationDirectoryState, PROJECTION_SETTINGS_AUTH,
    PolicyFeaturesState, PolicyScriptFeaturesState, ProjectionSettingsFeatures,
    ProjectionSettingsFeaturesState, RegistryFeaturesState, ReleaseHealthState,
    ReleasePipelineFeaturesState, ReleaseSignalFeaturesState, TriggerFeaturesState,
};
use crate::{
    grpc::{
        artifacts::ArtifactServer,
        authorize::ServerAuthorizer,
        destinations::DestinationServer,
        release::{ReleaseFeatures, ReleaseServer},
        users::UsersServer,
    },
    runner_manager::RunnerManager,
    state::State,
};

mod approvals;
mod apps;
mod artifacts;
pub(crate) mod authorize;
mod destinations;
mod environments;
mod error;
mod event_sinks;
mod event_subscriptions;
mod events;
mod notifications;
mod oauth_apps;
mod org_rules;
mod organisations;
mod policies;
mod policy_scripts;
mod registry;
mod release;
mod release_drift;
mod release_health;
pub(crate) mod release_pipelines;
mod release_signals;
pub mod runner;
pub(crate) mod secrets;
mod status;
mod terraform_state;
mod triggers;
mod users;

pub struct GrpcServer {
    pub host: SocketAddr,
    pub state: State,
    pub runner_manager: RunnerManager,
    pub meter: Option<opentelemetry_sdk::metrics::SdkMeterProvider>,
}

impl GrpcServer {
    pub async fn serve(&self, cancellation_token: CancellationToken) -> anyhow::Result<()> {
        tracing::info!("serving grpc on {}", self.host);

        let (_health_reporter, health_service) = tonic_health::server::health_reporter();
        let triggers = self.state.trigger_features();
        let pipeline = CommandPipeline::new(self.state.event_store.clone());
        let presets = ReconcileProjectPresets::new(pipeline.clone());
        let auth = Authorizer::new(ServerAuthorizer::new(self.state.db.clone()));

        let observations = self.state.github_pr_observation_feature().await?;
        let routes = telemetry::Routes::new(self.meter.as_ref())
            .add_service(health_service)
            .add_service(StatusServiceServer::new(StatusServer {
                state: self.state.clone(),
            }))
            .add_service(RegistryServiceServer::new(RegistryServer {
                features: self.state.registry_features(),
            }))
            .add_service(ArtifactServiceServer::new(ArtifactServer {
                features: self.state.artifact_features(),
            }))
            .add_service(ReleaseServiceServer::new(ReleaseServer {
                state: self.state.clone(),
                features: ReleaseFeatures {
                    evaluate: triggers.evaluate.clone(),
                    update_project: UpdateProject::new(pipeline, presets, auth),
                },
            }))
            .add_service(crate::infrastructure::runtime::release_intent_rpc::adapter(
                self.state.release_intent_query(),
            ))
            .add_service(ConnectAdapter::<ProjectionSettingsServer>::new(
                Router::new().add_service(Arc::new(ProjectionSettingsServer {
                    features: self.state.projection_settings_features(),
                })),
                PROJECTION_SETTINGS_AUTH,
            ))
            .add_service(DestinationServiceServer::new(DestinationServer {
                features: self.state.destination_features(),
            }))
            .add_service(UsersServiceServer::new(UsersServer {
                state: self.state.clone(),
            }))
            .add_service(OrganisationServiceServer::new(OrganisationsServer {
                features: self.state.organisation_features(),
            }))
            .add_service(OAuthAppsServiceServer::new(oauth_apps::OAuthAppsServer {
                state: self.state.clone(),
            }))
            .add_service(AppServiceServer::new(apps::AppsServer {
                features: self.state.app_features(),
            }))
            .add_service(EnvironmentServiceServer::new(
                environments::EnvironmentsServer {
                    features: self.state.environment_features(),
                },
            ))
            .add_service(NotificationServiceServer::new(
                notifications::NotificationsServer {
                    features: self.state.notification_features(),
                    notifications: self.state.notifications(),
                    db: self.state.db.clone(),
                },
            ))
            .add_service(TriggerServiceServer::new(triggers::TriggersServer {
                features: triggers,
            }))
            .add_service(PolicyServiceServer::new(policies::PoliciesServer {
                features: self.state.policy_features(),
                db: self.state.db.clone(),
                nats: self.state.nats.clone(),
                policies: self.state.policy_registry(),
                releases: self.state.release_registry(),
                users: self.state.user_service(),
            }))
            .add_service(PolicyScriptServiceServer::new(
                policy_scripts::PolicyScriptsServer {
                    features: self.state.policy_script_features(),
                },
            ))
            .add_service(ReleasePipelineServiceServer::new(
                release_pipelines::ReleasePipelinesServer {
                    features: self.state.release_pipeline_features(),
                },
            ))
            .add_service(OrgRuleSetServiceServer::new(org_rules::OrgRulesServer {
                features: self.state.org_rule_features(),
            }))
            .add_service(EventServiceServer::new(events::EventsServer {
                features: self.state.event_features(),
            }))
            .add_service(SecretServiceServer::new(secrets::SecretsServer {
                state: self.state.clone(),
            }))
            .add_service(EventSinkServiceServer::new(event_sinks::EventSinksServer {
                features: self.state.event_sink_features(),
            }))
            .add_service(ApprovalServiceServer::new(approvals::ApprovalsServer {
                features: self.state.approval_features(),
            }))
            .add_service(EventSubscriptionServiceServer::new(
                event_subscriptions::EventSubscriptionsServer {
                    features: self.state.event_subscription_features(),
                },
            ))
            .add_service(RunnerServiceServer::new(runner::RunnerServer {
                state: self.state.clone(),
                runner_manager: self.runner_manager.clone(),
                shutdown: cancellation_token.clone(),
            }))
            .add_service(ReleaseHealthServiceServer::new(
                release_health::ReleaseHealthServer {
                    features: self.state.release_health_features(),
                },
            ))
            .add_service(SignalServiceServer::new(release_signals::SignalServer {
                features: self.state.release_signal_features(),
            }))
            .add_service(TerraformStateServiceServer::new(
                terraform_state::TerraformStateServer {
                    state: self.state.clone(),
                },
            ));
        let routes = if let Some(record) = observations {
            routes.add_service(GithubPrObservationServer::adapter(record))
        } else {
            routes
        };
        let (routes, telemetry) = routes.finish().await;

        let layer = tower::ServiceBuilder::new()
            .option_layer(telemetry)
            .layer(log_layer::LogMiddlewareLayer::default())
            .layer(auth_layer::AuthMiddlewareLayer::new(self.state.clone()))
            .into_inner();

        tonic::transport::Server::builder()
            .layer(layer)
            .add_routes(routes)
            .serve_with_shutdown(
                self.host,
                async move { cancellation_token.cancelled().await },
            )
            .await?;

        Ok(())
    }
}

struct GithubPrObservationServer {
    record: RecordGithubPrObservation,
}

impl GithubPrObservationServer {
    fn adapter(record: RecordGithubPrObservation) -> ConnectAdapter<Self> {
        ConnectAdapter::new(
            Router::new().add_service(Arc::new(Self { record })),
            GITHUB_PR_OBSERVATION_AUTH,
        )
    }
}

impl ConnectService for GithubPrObservationServer {
    const NAME: &'static str = connect_wire::GITHUB_PR_OBSERVATION_SERVICE_SERVICE_NAME;
}

impl connect_wire::GithubPrObservationService for GithubPrObservationServer {
    async fn record_github_pr_observation<'a>(
        &'a self,
        ctx: RequestContext,
        request: ServiceRequest<'_, connect_wire::RecordGithubPrObservationRequest>,
    ) -> ServiceResult<
        impl Encodable<connect_wire::RecordGithubPrObservationResponse> + Send + use<'a>,
    > {
        self.record.connect(ctx, request).await
    }
}

struct ProjectionSettingsServer {
    features: ProjectionSettingsFeatures,
}

impl ConnectService for ProjectionSettingsServer {
    const NAME: &'static str = connect_wire::PROJECTION_SETTINGS_SERVICE_SERVICE_NAME;
}

impl connect_wire::ProjectionSettingsService for ProjectionSettingsServer {
    async fn get_projection_settings<'a>(
        &'a self,
        ctx: RequestContext,
        request: ServiceRequest<'_, connect_wire::GetProjectionSettingsRequest>,
    ) -> ServiceResult<impl Encodable<connect_wire::GetProjectionSettingsResponse> + Send + use<'a>>
    {
        self.features.get.connect(ctx, request).await
    }

    async fn set_projection_settings<'a>(
        &'a self,
        ctx: RequestContext,
        request: ServiceRequest<'_, connect_wire::SetProjectionSettingsRequest>,
    ) -> ServiceResult<impl Encodable<connect_wire::SetProjectionSettingsResponse> + Send + use<'a>>
    {
        self.features.set.connect(ctx, request).await
    }
}

pub(crate) mod auth_layer;
mod log_layer;
mod telemetry;

#[cfg(test)]
mod github_pr_observation_tests {
    use std::num::NonZeroU64;

    use bytes::Bytes;
    use forest_persistence::repositories::github_pr_observations::RepositoryScope;
    use http::{Request, StatusCode};
    use http_body_util::Full;
    use serde_json::{Value, json};
    use tonic::body::Body;
    use tower::ServiceExt;
    use uuid::Uuid;

    use super::*;
    use crate::actor::Actor;

    #[tokio::test]
    async fn unauthenticated_or_foreign_github_observations_do_not_reach_storage() {
        let pool = sqlx::PgPool::connect_lazy("postgres://localhost/unused").unwrap();
        pool.close().await;
        let tenant_id = Uuid::from_u128(1);
        let service = GithubPrObservationServer::adapter(RecordGithubPrObservation::new(
            pool,
            RepositoryScope {
                organisation_id: tenant_id,
                installation_id: NonZeroU64::new(7).unwrap(),
                repository_id: NonZeroU64::new(47).unwrap(),
            },
            NonZeroU64::new(59).unwrap(),
        ));
        let foreign_app = Actor::App {
            app_id: Uuid::from_u128(2),
            organisation_id: Uuid::from_u128(3),
            scopes: None,
        };
        let platform = Actor::ServiceAccount {
            service_account_id: Uuid::nil(),
        };
        for (actor, installation, repo, hint, expected) in [
            (
                None,
                "7",
                "47",
                json!({"prNumber": "59"}),
                StatusCode::UNAUTHORIZED,
            ),
            (
                Some(&foreign_app),
                "7",
                "47",
                json!({"prNumber": "59"}),
                StatusCode::FORBIDDEN,
            ),
            (
                Some(&platform),
                "8",
                "47",
                json!({"prNumber": "59"}),
                StatusCode::NOT_FOUND,
            ),
            (
                Some(&platform),
                "7",
                "48",
                json!({"branchMoved": true}),
                StatusCode::NOT_FOUND,
            ),
            (
                Some(&platform),
                "7",
                "47",
                json!({"prNumber": "60"}),
                StatusCode::NOT_FOUND,
            ),
            (
                Some(&platform),
                "7",
                "47",
                json!({"branchMoved": false}),
                StatusCode::BAD_REQUEST,
            ),
            (
                Some(&platform),
                "7",
                "47",
                json!({"validationCheckRunId": "0"}),
                StatusCode::BAD_REQUEST,
            ),
            (
                Some(&platform),
                "7",
                "47",
                json!({}),
                StatusCode::BAD_REQUEST,
            ),
        ] {
            let mut input = json!({
                "deliveryId": "01920a8c-89e2-7000-8000-000000000001",
                "installationId": installation,
                "repositoryId": repo,
            });
            if let (Value::Object(input), Value::Object(hint)) = (&mut input, hint) {
                input.extend(hint);
            }
            let mut request = Request::post(
                connect_wire::GITHUB_PR_OBSERVATION_SERVICE_RECORD_GITHUB_PR_OBSERVATION_SPEC
                    .procedure,
            )
            .header(http::header::CONTENT_TYPE, "application/json")
            .header("connect-protocol-version", "1")
            .body(Body::new(Full::new(Bytes::from(input.to_string()))))
            .unwrap();
            if let Some(actor) = actor {
                request.extensions_mut().insert(actor.clone());
            }
            let response = service.clone().oneshot(request).await.unwrap();
            assert_eq!(response.status(), expected, "input: {input}");
        }
    }
}

impl notmad::Component for GrpcServer {
    fn info(&self) -> notmad::ComponentInfo {
        "forest-server/grpc".into()
    }

    async fn run(&self, cancellation_token: CancellationToken) -> Result<(), MadError> {
        self.serve(cancellation_token)
            .await
            .map_err(MadError::Inner)?;

        Ok(())
    }
}
