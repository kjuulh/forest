use forest_grpc_interface::{ReleaseHealthEvent, WatchReleaseHealthRequest};
use forest_grpc_mapping::release_health as wire;
use futures::StreamExt;
use tokio_stream::wrappers::ReceiverStream;
use tonic::{Request, Response, Status};

use super::WatchReleaseHealth;

impl WatchReleaseHealth {
    pub async fn grpc(
        &self,
        request: Request<WatchReleaseHealthRequest>,
    ) -> Result<Response<ReceiverStream<Result<ReleaseHealthEvent, Status>>>, Status> {
        let actor = self.auth.actor(request.extensions())?;
        let req = request.into_inner();
        let release_intent_id = wire::parse_id("release_intent_id", &req.release_intent_id)?;
        self.auth
            .require_intent_access(&actor, release_intent_id)
            .await?;

        let subscribe = self.clone().handle(release_intent_id);
        let (tx, rx) = tokio::sync::mpsc::channel(32);
        tokio::spawn(async move {
            let mut sub = match subscribe.await {
                Ok(s) => s,
                Err(e) => {
                    tracing::error!(target: "forest_server::grpc::release_health", error = %e, "failed to subscribe to health events");
                    return;
                }
            };

            while let Some(payload) = sub.next().await {
                let event = match wire::event(&payload) {
                    Ok(event) => event,
                    Err(_) => continue,
                };

                if tx.send(Ok(event)).await.is_err() {
                    break;
                }
            }
        });

        Ok(Response::new(ReceiverStream::new(rx)))
    }
}
