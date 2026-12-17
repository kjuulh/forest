use forest_features::{
    commands::record_approval_notification::RecordApprovalNotification,
    queries::{
        get_approval::GetApproval, list_approval_notifications::ListApprovalNotifications,
        list_approvals::ListApprovals,
    },
};
use forest_infrastructure::{ports::clock::Clock, runtime::authorize::Authorizer};
use forest_persistence::repositories::{
    approval_notifications::{ApprovalNotifications, PgApprovalNotifications},
    approvals::{Approvals, PgApprovals},
};
use forest_pipeline::CommandPipeline;

use crate::{grpc::authorize::ServerAuthorizer, services::release_owner};

use super::State;

#[derive(Clone)]
pub struct ApprovalFeatures {
    pub get: GetApproval,
    pub list: ListApprovals,
    pub record_notification: RecordApprovalNotification,
    pub list_notifications: ListApprovalNotifications,
}

pub trait ApprovalFeaturesState {
    fn approval_features(&self) -> ApprovalFeatures;
}

impl ApprovalFeaturesState for State {
    fn approval_features(&self) -> ApprovalFeatures {
        let auth = Authorizer::new(ServerAuthorizer::new(self.db.clone()));
        let approvals = Approvals::new(PgApprovals::new(self.db.clone()));
        let notifications =
            ApprovalNotifications::new(PgApprovalNotifications::new(self.db.clone()));
        let pipeline = CommandPipeline::new(self.event_store.clone());
        // Approvals use the release path's existing recipient policy without owning it.
        let resolve_author: forest_grpc_mapping::approvals::ResolveAuthor =
            |metadata, source, actor| {
                (
                    release_owner::personal_recipient(metadata, source, actor).ok(),
                    release_owner::personal_recipient_attribution(metadata, source, actor),
                )
            };
        ApprovalFeatures {
            get: GetApproval::new(approvals.clone(), auth.clone(), resolve_author),
            list: ListApprovals::new(approvals, auth.clone(), resolve_author),
            record_notification: RecordApprovalNotification::new(
                pipeline,
                notifications.clone(),
                auth.clone(),
                Clock::system(),
            ),
            list_notifications: ListApprovalNotifications::new(notifications, auth),
        }
    }
}
