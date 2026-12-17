use std::net::SocketAddr;

use anyhow::Context;
use notmad::{Component, ComponentInfo, MadError};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

use forest_infrastructure::ports::object_store::ObjectStore;

use crate::webhooks;

pub struct ServeHttp {
    pub host: SocketAddr,
    pub object_store: ObjectStore,
    pub db: sqlx::PgPool,
    pub event_store: mire::EventStore,
}

impl Component for ServeHttp {
    fn info(&self) -> ComponentInfo {
        "forest-server/http".into()
    }

    async fn run(&self, cancellation_token: CancellationToken) -> Result<(), MadError> {
        let router = axum::Router::new()
            .merge(nostatus::axum_routes(nostatus::global()))
            .merge(crate::oci_registry::oci_routes(self.object_store.clone()))
            .merge(webhooks::webhook_routes(webhooks::WebhookState {
                db: self.db.clone(),
                event_store: self.event_store.clone(),
            }));

        let listener = TcpListener::bind(&self.host)
            .await
            .context("failed to bind to port")?;

        tracing::info!("OCI registry available at http://{}/v2/", self.host);

        axum::serve(listener, router.into_make_service())
            .with_graceful_shutdown(async move {
                cancellation_token.cancelled().await;
            })
            .await
            .context("http server failed")?;

        Ok(())
    }
}
