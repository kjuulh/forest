use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use forage_grpc::approval_service_server::{ApprovalService, ApprovalServiceServer};
use forage_grpc::event_service_server::{EventService, EventServiceServer};
use forage_grpc::event_subscription_service_server::{
    EventSubscriptionService, EventSubscriptionServiceServer,
};
use forage_grpc::*;
use tokio::sync::mpsc;
use tonic::{Request, Response, Status};

use crate::forest_client::GrpcForestClient;

type EventStream =
    std::pin::Pin<Box<dyn futures_util::Stream<Item = Result<OrgEvent, Status>> + Send>>;

#[derive(Default)]
pub(crate) struct ForestState {
    pub subscriptions: Vec<EventSubscription>,
    pub created: Vec<CreateEventSubscriptionRequest>,
    pub updated: Vec<UpdateEventSubscriptionRequest>,
    pub acknowledged: Vec<i64>,
    pub approvals: HashMap<String, Approval>,
    pub notifications: Vec<ApprovalNotification>,
    events: Option<mpsc::UnboundedReceiver<OrgEvent>>,
}

#[derive(Clone)]
pub(crate) struct FakeForest {
    pub state: Arc<Mutex<ForestState>>,
    pub grpc: GrpcForestClient,
}

impl FakeForest {
    /// Also returns the sender of the durable subscription's events;
    /// dropping it ends the stream.
    pub async fn start() -> (Self, mpsc::UnboundedSender<OrgEvent>) {
        let state = Arc::new(Mutex::new(ForestState::default()));
        let svc = Svc(state.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let incoming = async_stream::stream! {
            loop {
                yield listener.accept().await.map(|(s, _)| s);
            }
        };
        tokio::spawn(
            tonic::transport::Server::builder()
                .add_service(EventServiceServer::new(svc.clone()))
                .add_service(EventSubscriptionServiceServer::new(svc.clone()))
                .add_service(ApprovalServiceServer::new(svc))
                .serve_with_incoming(incoming),
        );
        let grpc = GrpcForestClient::connect_lazy(&format!("http://{addr}")).unwrap();
        let forest = Self { state, grpc };
        let events = forest.next_stream();
        (forest, events)
    }

    /// The sender for the next durable subscriber, as Forest serves a
    /// reconnecting consumer.
    pub fn next_stream(&self) -> mpsc::UnboundedSender<OrgEvent> {
        let (tx, rx) = mpsc::unbounded_channel();
        self.state.lock().unwrap().events = Some(rx);
        tx
    }

    pub fn set_approval(&self, a: Approval) {
        self.state.lock().unwrap().approvals.insert(a.id.clone(), a);
    }

    pub async fn acknowledged(&self, n: usize) -> Vec<i64> {
        for _ in 0..1000 {
            let acks = self.state.lock().unwrap().acknowledged.clone();
            if acks.len() >= n {
                return acks;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("{n} events were never acknowledged");
    }
}

#[derive(Clone)]
struct Svc(Arc<Mutex<ForestState>>);

#[tonic::async_trait]
impl EventService for Svc {
    type SubscribeStream = EventStream;
    type SubscribeDurableStream = EventStream;

    async fn subscribe(
        &self,
        _: Request<SubscribeEventsRequest>,
    ) -> Result<Response<EventStream>, Status> {
        Err(Status::unimplemented("subscribe"))
    }

    async fn subscribe_durable(
        &self,
        _: Request<SubscribeDurableRequest>,
    ) -> Result<Response<EventStream>, Status> {
        let Some(mut rx) = self.0.lock().unwrap().events.take() else {
            return Err(Status::unavailable("already subscribed"));
        };
        Ok(Response::new(Box::pin(async_stream::stream! {
            while let Some(event) = rx.recv().await {
                yield Ok(event);
            }
        })))
    }

    async fn acknowledge_events(
        &self,
        req: Request<AcknowledgeEventsRequest>,
    ) -> Result<Response<AcknowledgeEventsResponse>, Status> {
        let sequence = req.into_inner().sequence;
        self.0.lock().unwrap().acknowledged.push(sequence);
        Ok(Response::new(AcknowledgeEventsResponse {
            cursor: sequence,
        }))
    }

    async fn list_integration_events(
        &self,
        _: Request<ListIntegrationEventsRequest>,
    ) -> Result<Response<ListIntegrationEventsResponse>, Status> {
        Err(Status::unimplemented("list_integration_events"))
    }
}

#[tonic::async_trait]
impl EventSubscriptionService for Svc {
    async fn create_event_subscription(
        &self,
        req: Request<CreateEventSubscriptionRequest>,
    ) -> Result<Response<CreateEventSubscriptionResponse>, Status> {
        let req = req.into_inner();
        let sub = EventSubscription {
            organisation: req.organisation.clone(),
            name: req.name.clone(),
            resource_types: req.resource_types.clone(),
            actions: req.actions.clone(),
            projects: req.projects.clone(),
            status: "active".into(),
            ..Default::default()
        };
        let mut st = self.0.lock().unwrap();
        st.created.push(req);
        st.subscriptions.push(sub.clone());
        Ok(Response::new(CreateEventSubscriptionResponse {
            subscription: Some(sub),
        }))
    }

    async fn update_event_subscription(
        &self,
        req: Request<UpdateEventSubscriptionRequest>,
    ) -> Result<Response<UpdateEventSubscriptionResponse>, Status> {
        let req = req.into_inner();
        let mut st = self.0.lock().unwrap();
        let Some(sub) = st.subscriptions.iter_mut().find(|s| s.name == req.name) else {
            return Err(Status::not_found("subscription"));
        };
        if let Some(status) = &req.status {
            sub.status = status.clone();
        }
        if req.update_filters {
            sub.resource_types = req.resource_types.clone();
            sub.actions = req.actions.clone();
            sub.projects = req.projects.clone();
        }
        let sub = sub.clone();
        st.updated.push(req);
        Ok(Response::new(UpdateEventSubscriptionResponse {
            subscription: Some(sub),
        }))
    }

    async fn delete_event_subscription(
        &self,
        _: Request<DeleteEventSubscriptionRequest>,
    ) -> Result<Response<DeleteEventSubscriptionResponse>, Status> {
        Err(Status::unimplemented("delete_event_subscription"))
    }

    async fn list_event_subscriptions(
        &self,
        _: Request<ListEventSubscriptionsRequest>,
    ) -> Result<Response<ListEventSubscriptionsResponse>, Status> {
        Ok(Response::new(ListEventSubscriptionsResponse {
            subscriptions: self.0.lock().unwrap().subscriptions.clone(),
        }))
    }
}

#[tonic::async_trait]
impl ApprovalService for Svc {
    async fn get_approval(
        &self,
        req: Request<GetApprovalRequest>,
    ) -> Result<Response<GetApprovalResponse>, Status> {
        let req = req.into_inner();
        match self.0.lock().unwrap().approvals.get(&req.id) {
            Some(a) if a.organisation == req.organisation => {
                Ok(Response::new(GetApprovalResponse {
                    approval: Some(a.clone()),
                }))
            }
            _ => Err(Status::not_found("approval")),
        }
    }

    async fn list_approvals(
        &self,
        _: Request<ListApprovalsRequest>,
    ) -> Result<Response<ListApprovalsResponse>, Status> {
        Err(Status::unimplemented("list_approvals"))
    }

    async fn record_approval_notification(
        &self,
        req: Request<RecordApprovalNotificationRequest>,
    ) -> Result<Response<RecordApprovalNotificationResponse>, Status> {
        let req = req.into_inner();
        let mut st = self.0.lock().unwrap();
        if let Some(kept) = st.notifications.iter().find(|n| {
            n.approval_id == req.approval_id && n.recipient_user_id == req.recipient_user_id
        }) {
            return Ok(Response::new(RecordApprovalNotificationResponse {
                notification: Some(kept.clone()),
                recorded: false,
            }));
        }
        let n = ApprovalNotification {
            organisation: req.organisation,
            approval_id: req.approval_id,
            recipient_user_id: req.recipient_user_id,
            slack_team_id: req.slack_team_id,
            slack_channel: req.slack_channel,
            slack_ts: req.slack_ts,
            notified_at: chrono::Utc::now().to_rfc3339(),
        };
        st.notifications.push(n.clone());
        Ok(Response::new(RecordApprovalNotificationResponse {
            notification: Some(n),
            recorded: true,
        }))
    }

    async fn list_approval_notifications(
        &self,
        req: Request<ListApprovalNotificationsRequest>,
    ) -> Result<Response<ListApprovalNotificationsResponse>, Status> {
        let req = req.into_inner();
        let notifications = self
            .0
            .lock()
            .unwrap()
            .notifications
            .iter()
            .filter(|n| n.organisation == req.organisation && n.approval_id == req.approval_id)
            .cloned()
            .collect();
        Ok(Response::new(ListApprovalNotificationsResponse {
            notifications,
        }))
    }
}
