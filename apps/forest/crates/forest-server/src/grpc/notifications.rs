use forest_grpc_interface::{notification_service_server::NotificationService, *};
use forest_grpc_mapping::notifications::notification_record_to_grpc;
use forest_persistence::repositories::notifications::{
    Audience, NotificationError, NotificationRecord, Notifications,
};
use sqlx::PgPool;
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;
use tonic::{Request, Response, Status};

use crate::{actor::Actor, grpc::authorize, state::NotificationFeatures, tokens::AppClaims};

pub(crate) struct NotificationsServer {
    pub features: NotificationFeatures,
    pub notifications: Notifications,
    pub db: PgPool,
}

const POLL_INTERVAL: std::time::Duration = std::time::Duration::from_secs(2);

#[async_trait::async_trait]
trait NotificationFeed: Send + Sync + 'static {
    async fn max_sequence(&self) -> anyhow::Result<i64>;

    async fn poll(
        &self,
        audience: &Audience,
        after_sequence: i64,
        organisation: Option<&str>,
        project: Option<&str>,
    ) -> anyhow::Result<Vec<NotificationRecord>>;
}

#[async_trait::async_trait]
impl NotificationFeed for Notifications {
    async fn max_sequence(&self) -> anyhow::Result<i64> {
        self.get_max_sequence()
            .await
            .map_err(NotificationError::into_inner)
    }

    async fn poll(
        &self,
        audience: &Audience,
        after_sequence: i64,
        organisation: Option<&str>,
        project: Option<&str>,
    ) -> anyhow::Result<Vec<NotificationRecord>> {
        self.poll_notifications(audience, after_sequence, organisation, project, 50)
            .await
            .map_err(NotificationError::into_inner)
    }
}

/// Fails with UNAVAILABLE when the current maximum cannot be read: starting
/// from 0 instead replays every notification ever sent to every integration.
async fn start_listening(
    feed: impl NotificationFeed,
    audience: Audience,
    organisation: Option<String>,
    project: Option<String>,
    poll_interval: std::time::Duration,
) -> Result<ReceiverStream<Result<Notification, tonic::Status>>, tonic::Status> {
    let mut last_sequence = feed.max_sequence().await.map_err(|e| {
        tracing::warn!("reading the notification cursor failed: {e:#}");
        tonic::Status::unavailable("notification cursor unavailable, retry")
    })?;

    let (tx, rx) = mpsc::channel(32);

    tokio::spawn(async move {
        loop {
            match feed
                .poll(
                    &audience,
                    last_sequence,
                    organisation.as_deref(),
                    project.as_deref(),
                )
                .await
            {
                Ok(notifications) => {
                    for notif in notifications {
                        if notif.sequence > last_sequence {
                            last_sequence = notif.sequence;
                        }
                        let grpc_notif = notification_record_to_grpc(notif);
                        if tx.send(Ok(grpc_notif)).await.is_err() {
                            return;
                        }
                    }
                }
                Err(e) => {
                    tracing::warn!("error polling notifications: {e:#}");
                    let _ = tx
                        .send(Err(tonic::Status::internal(format!(
                            "error polling notifications: {e}"
                        ))))
                        .await;
                    return;
                }
            }

            tokio::time::sleep(poll_interval).await;
        }
    });

    Ok(ReceiverStream::new(rx))
}

fn extract_audience(extensions: &http::Extensions) -> Result<Audience, tonic::Status> {
    if let Some(actor) = extensions.get::<Actor>() {
        return Ok(Audience::from_actor(actor));
    }
    if let Some(claims) = extensions.get::<AppClaims>() {
        return claims
            .user_id
            .parse()
            .map(Audience::Personal)
            .map_err(|_| tonic::Status::internal("invalid user_id in token"));
    }
    Err(tonic::Status::unauthenticated("missing auth context"))
}

#[async_trait::async_trait]
impl NotificationService for NotificationsServer {
    async fn get_notification_preferences(
        &self,
        request: Request<GetNotificationPreferencesRequest>,
    ) -> Result<Response<GetNotificationPreferencesResponse>, Status> {
        self.features
            .get_notification_preferences
            .grpc(request)
            .await
    }

    async fn get_user_notification_preferences(
        &self,
        request: Request<GetUserNotificationPreferencesRequest>,
    ) -> Result<Response<GetNotificationPreferencesResponse>, Status> {
        self.features
            .get_user_notification_preferences
            .grpc(request)
            .await
    }

    async fn set_notification_preference(
        &self,
        request: Request<SetNotificationPreferenceRequest>,
    ) -> Result<Response<SetNotificationPreferenceResponse>, Status> {
        self.features
            .set_notification_preference
            .grpc(request)
            .await
    }

    async fn reset_notification_preference(
        &self,
        request: Request<ResetNotificationPreferenceRequest>,
    ) -> Result<Response<ResetNotificationPreferenceResponse>, Status> {
        self.features
            .reset_notification_preference
            .grpc(request)
            .await
    }

    async fn list_notifications(
        &self,
        request: Request<ListNotificationsRequest>,
    ) -> Result<Response<ListNotificationsResponse>, Status> {
        self.features.list_notifications.grpc(request).await
    }

    type ListenNotificationsStream = ReceiverStream<Result<Notification, tonic::Status>>;

    async fn listen_notifications(
        &self,
        request: tonic::Request<ListenNotificationsRequest>,
    ) -> std::result::Result<tonic::Response<Self::ListenNotificationsStream>, tonic::Status> {
        tracing::debug!("listen_notifications stream");

        let audience = extract_audience(request.extensions())?;
        let actor = request.extensions().get::<Actor>().cloned();

        let req = request.into_inner();
        let organisation =
            authorize::notification_organisation(&self.db, actor.as_ref(), req.organisation)
                .await?;
        let project = req.project;

        let stream = start_listening(
            self.notifications.clone(),
            audience,
            organisation,
            project,
            POLL_INTERVAL,
        )
        .await?;

        Ok(Response::new(stream))
    }
}

#[cfg(test)]
#[path = "notifications_tests.rs"]
mod tests;
