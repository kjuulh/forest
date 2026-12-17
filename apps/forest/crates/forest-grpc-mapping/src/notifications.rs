use forest_grpc_interface::{
    GetNotificationPreferencesResponse, ListNotificationsResponse, Notification,
    NotificationChannel, NotificationPreference, NotificationType, ReleaseContext,
};
use forest_persistence::repositories::notifications::{
    NotificationError, NotificationPreferenceRecord, NotificationRecord,
    ReleaseContext as StoredReleaseContext,
};

use crate::error::legacy_internal_status;

pub fn to_status(error: NotificationError) -> tonic::Status {
    legacy_internal_status(error.into_inner())
}

pub fn preference_key(
    kind: NotificationType,
    channel: NotificationChannel,
) -> (&'static str, &'static str) {
    (
        notification_type_to_str(kind),
        notification_channel_to_str(channel),
    )
}

pub fn preference(record: NotificationPreferenceRecord) -> NotificationPreference {
    NotificationPreference {
        notification_type: notification_type_from_str(&record.notification_type).into(),
        channel: notification_channel_from_str(&record.channel).into(),
        enabled: record.enabled,
    }
}

pub fn preferences(
    records: Vec<NotificationPreferenceRecord>,
) -> GetNotificationPreferencesResponse {
    GetNotificationPreferencesResponse {
        preferences: records.into_iter().map(preference).collect(),
    }
}

pub fn list(records: Vec<NotificationRecord>) -> ListNotificationsResponse {
    let next_page_token = records
        .last()
        .map(|n| n.sequence.to_string())
        .unwrap_or_default();
    ListNotificationsResponse {
        notifications: records
            .into_iter()
            .map(notification_record_to_grpc)
            .collect(),
        next_page_token,
    }
}

fn notification_type_to_str(t: NotificationType) -> &'static str {
    match t {
        NotificationType::ReleaseAnnotated => "RELEASE_ANNOTATED",
        NotificationType::ReleaseStarted => "RELEASE_STARTED",
        NotificationType::ReleaseSucceeded => "RELEASE_SUCCEEDED",
        NotificationType::ReleaseFailed => "RELEASE_FAILED",
        NotificationType::Unspecified => "UNSPECIFIED",
    }
}

fn notification_type_from_str(s: &str) -> NotificationType {
    match s {
        "RELEASE_ANNOTATED" => NotificationType::ReleaseAnnotated,
        "RELEASE_STARTED" => NotificationType::ReleaseStarted,
        "RELEASE_SUCCEEDED" => NotificationType::ReleaseSucceeded,
        "RELEASE_FAILED" => NotificationType::ReleaseFailed,
        _ => NotificationType::Unspecified,
    }
}

fn notification_channel_to_str(c: NotificationChannel) -> &'static str {
    match c {
        NotificationChannel::Cli => "CLI",
        NotificationChannel::Slack => "SLACK",
        NotificationChannel::Unspecified => "CLI",
    }
}

fn notification_channel_from_str(s: &str) -> NotificationChannel {
    match s {
        "CLI" => NotificationChannel::Cli,
        "SLACK" => NotificationChannel::Slack,
        _ => NotificationChannel::Unspecified,
    }
}

fn release_context_to_grpc(ctx: StoredReleaseContext) -> ReleaseContext {
    ReleaseContext {
        slug: ctx.slug.unwrap_or_default(),
        organisation: String::new(),
        project: String::new(),
        artifact_id: ctx.artifact_id.unwrap_or_default(),
        release_intent_id: ctx.release_intent_id.unwrap_or_default(),
        destination: ctx.destination.unwrap_or_default(),
        environment: ctx.environment.unwrap_or_default(),
        source_username: ctx.source_username.unwrap_or_default(),
        source_email: ctx.source_email.unwrap_or_default(),
        source_user_id: ctx.source_user_id.unwrap_or_default(),
        commit_sha: ctx.commit_sha.unwrap_or_default(),
        commit_branch: ctx.commit_branch.unwrap_or_default(),
        context_title: ctx.context_title.unwrap_or_default(),
        context_description: ctx.context_description.unwrap_or_default(),
        context_web: ctx.context_web.unwrap_or_default(),
        error_message: ctx.error_message.unwrap_or_default(),
        destination_count: ctx.destination_count,
        source_attribution: ctx.source_attribution.unwrap_or_default(),
    }
}

pub fn notification_record_to_grpc(r: NotificationRecord) -> Notification {
    Notification {
        id: r.id.to_string(),
        notification_type: notification_type_from_str(&r.notification_type).into(),
        title: r.title,
        body: r.body,
        organisation: r.organisation,
        project: r.project,
        release_context: Some(release_context_to_grpc(r.release_context)),
        created_at: r.created_at.to_rfc3339(),
    }
}
