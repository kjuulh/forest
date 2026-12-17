mod grpc;

use anyhow::Context;
use forest_domain::approvals::notifications::{RecordNotification, stream_id};
use forest_infrastructure::{ports::clock::Clock, runtime::authorize::Authorizer};
use forest_persistence::{
    projections::approval_notifications::ApprovalNotificationRows,
    repositories::{
        approval_notifications::{ApprovalNotifications, Notification},
        approvals,
    },
};
use forest_pipeline::{CommandPipeline, Outcome, handled};

#[derive(Clone)]
pub struct RecordApprovalNotification {
    pipeline: CommandPipeline,
    notifications: ApprovalNotifications,
    auth: Authorizer,
    clock: Clock,
}

impl RecordApprovalNotification {
    pub fn new(
        pipeline: CommandPipeline,
        notifications: ApprovalNotifications,
        auth: Authorizer,
        clock: Clock,
    ) -> Self {
        Self {
            pipeline,
            notifications,
            auth,
            clock,
        }
    }

    pub async fn handle(
        &self,
        command: RecordNotification,
    ) -> anyhow::Result<Option<(Notification, bool)>> {
        let id = stream_id(&command.approval_id, command.recipient_user_id);
        let organisation = command.organisation.clone();
        let approval_id = command.approval_id.clone();
        let recipient = command.recipient_user_id;

        let mut batch = self.pipeline.batch().await?;
        if !approvals::exists_in(batch.connection(), &organisation, &approval_id).await? {
            return Ok(None);
        }
        let recorded = match batch
            .record_in(
                "record_approval_notification",
                &id,
                Some(&organisation),
                |root| handled(command, root),
                ApprovalNotificationRows,
            )
            .await
        {
            Ok(Outcome::Recorded(_)) => {
                batch.commit().await?;
                true
            }
            Ok(Outcome::Unchanged(_)) => {
                drop(batch);
                false
            }
            Ok(Outcome::Refused(never)) => match never {},
            Err(error) if error.is_concurrency_conflict() => {
                drop(batch);
                false
            }
            Err(error) => return Err(error.into()),
        };

        // read-after-write: a racing or duplicate delivery returns the first writer's row.
        let notification = self
            .notifications
            .get(&organisation, &approval_id, recipient)
            .await?
            .context("a recorded delivery is projected")?;
        Ok(Some((notification, recorded)))
    }
}
