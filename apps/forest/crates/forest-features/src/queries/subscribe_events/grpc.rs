use forest_grpc_interface::{OrgEvent, SubscribeEventsRequest};
use forest_grpc_mapping::{error::internal_message_status, events::org_event};
use forest_persistence::repositories::org_event_log::OrgEventFilter;
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;
use tonic::{Request, Response, Status};

use super::{EventStream, SubscribeEvents};

impl SubscribeEvents {
    pub async fn grpc(
        &self,
        request: Request<SubscribeEventsRequest>,
    ) -> Result<Response<ReceiverStream<Result<OrgEvent, Status>>>, Status> {
        let actor = self.auth.actor(request.extensions())?;
        let req = request.into_inner();
        if req.organisation.is_empty() {
            return Err(Status::invalid_argument("organisation is required"));
        }
        self.auth
            .require_org_member(&actor, &req.organisation)
            .await?;

        let filter = OrgEventFilter {
            organisation: req.organisation,
            project: (!req.project.is_empty()).then_some(req.project),
            resource_types: req.resource_types,
            actions: req.actions,
        };
        let stream = self.handle(filter, req.since_sequence).await.map_err(|e| {
            internal_message_status(format_args!("failed to fetch max sequence: {e:#}"))
        })?;
        Ok(Response::new(spawn_stream(stream)))
    }
}

pub(in crate::queries) fn spawn_stream(
    stream: EventStream,
) -> ReceiverStream<Result<OrgEvent, Status>> {
    let (tx, rx) = mpsc::channel(64);
    tokio::spawn(async move {
        if let Err(e) = stream.run(|event| tx.send(Ok(org_event(event)))).await {
            tracing::error!(target: "forest_server::grpc::events", "failed to subscribe to NATS for org events: {e}");
            let _ = tx
                .send(Err(Status::internal("failed to initialize stream")))
                .await;
        }
    });
    ReceiverStream::new(rx)
}
