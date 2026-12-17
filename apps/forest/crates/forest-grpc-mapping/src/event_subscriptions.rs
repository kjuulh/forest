use forest_grpc_interface::EventSubscription;
use forest_persistence::repositories::event_subscriptions::{
    EventSubscriptionsError, SubscriptionRecord,
};
use tonic::Status;

use crate::error::legacy_internal_status;

pub fn to_proto(record: SubscriptionRecord) -> EventSubscription {
    EventSubscription {
        id: record.id.to_string(),
        organisation: record.organisation,
        name: record.name,
        resource_types: record.resource_types,
        actions: record.actions,
        projects: record.projects,
        status: record.status,
        cursor: record.cursor,
        created_at: record.created_at.to_rfc3339(),
        updated_at: record.updated_at.to_rfc3339(),
    }
}

pub fn to_status(error: EventSubscriptionsError, operation: &'static str) -> Status {
    let EventSubscriptionsError::Internal(error) = error;
    legacy_internal_status(error.context(operation))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tonic::Code;

    #[test]
    fn a_missing_subscription_is_internal_deletion() {
        let status = to_status(
            anyhow::anyhow!("subscription not found").into(),
            "delete event subscription",
        );
        assert_eq!(
            (status.code(), status.message()),
            (Code::Internal, "delete event subscription")
        );
    }

    #[test]
    fn a_write_failure_keeps_the_operation_as_its_message() {
        let status = to_status(
            anyhow::anyhow!("connection refused").into(),
            "create event subscription",
        );
        assert_eq!(
            (status.code(), status.message()),
            (Code::Internal, "create event subscription")
        );
    }

    #[test]
    fn subscription_wire_record_keeps_filters_and_rfc3339_times() {
        let record = to_proto(SubscriptionRecord {
            id: uuid::Uuid::nil(),
            organisation: "org".into(),
            name: "integrations".into(),
            resource_types: vec!["component".into()],
            actions: vec!["published".into()],
            projects: vec!["api".into()],
            status: "paused".into(),
            cursor: 41,
            created_at: "2026-12-17T01:02:03.456Z".parse().unwrap(),
            updated_at: "2026-12-17T01:02:04.456Z".parse().unwrap(),
        });
        assert_eq!(record.id, "00000000-0000-0000-0000-000000000000");
        assert_eq!(record.organisation, "org");
        assert_eq!(record.name, "integrations");
        assert_eq!(record.resource_types, vec!["component"]);
        assert_eq!(record.actions, vec!["published"]);
        assert_eq!(record.projects, vec!["api"]);
        assert_eq!(record.status, "paused");
        assert_eq!(record.cursor, 41);
        assert_eq!(record.created_at, "2026-12-17T01:02:03.456+00:00");
        assert_eq!(record.updated_at, "2026-12-17T01:02:04.456+00:00");
    }
}
