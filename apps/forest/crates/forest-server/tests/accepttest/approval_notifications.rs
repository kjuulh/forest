use std::sync::Arc;

use forest_domain::approvals::notifications::{ApprovalNotificationEvent, stream_id};
use forest_grpc_interface::approval_service_client::ApprovalServiceClient;
use forest_grpc_interface::*;
use forest_persistence::projections::approval_notifications::ApprovalNotificationRows;
use mire::{HandledEvent, RecordedEvent, TransactionalEventHandler};
use uuid::Uuid;

use crate::accepttest::fixtures::{
    Fixture, RESTRICTED_FIXTURE_SERVICE_ACCOUNT_KEY, fixture, restricted_fixture,
};

fn authed<T>(token: &str, inner: T) -> tonic::Request<T> {
    let mut req = tonic::Request::new(inner);
    req.metadata_mut().insert(
        "authorization",
        format!("Bearer {token}").parse().expect("metadata"),
    );
    req
}

fn service<T>(inner: T) -> tonic::Request<T> {
    authed(RESTRICTED_FIXTURE_SERVICE_ACCOUNT_KEY, inner)
}

async fn approval(db: &sqlx::PgPool) -> (String, String) {
    let organisation = format!("approval-dm-org-{}", Uuid::now_v7());
    let intent = Uuid::now_v7();
    let id = format!("{intent}/plan/plan-prod");
    sqlx::query!(
        r#"INSERT INTO approvals
               (id, organisation, project, intent_id, stage_id, environment, status,
                requested_at, stream_version, kind)
           VALUES ($1, $2, 'agent-gateway', $3, 'plan-prod', 'prod', 'open', now(), 1, 'plan')"#,
        id,
        organisation,
        intent,
    )
    .execute(db)
    .await
    .expect("seed approval");
    (organisation, id)
}

fn record(
    organisation: &str,
    approval_id: &str,
    recipient: Uuid,
    ts: &str,
) -> RecordApprovalNotificationRequest {
    RecordApprovalNotificationRequest {
        organisation: organisation.into(),
        approval_id: approval_id.into(),
        recipient_user_id: recipient.to_string(),
        slack_team_id: "T0001".into(),
        slack_channel: "D0001".into(),
        slack_ts: ts.into(),
    }
}

async fn member_token(f: &Fixture) -> String {
    let username = format!("approval-dm-{}", Uuid::now_v7());
    f.users()
        .register(RegisterRequest {
            username: username.clone(),
            email: format!("{username}@example.com"),
            password: "TestPassword123!".into(),
        })
        .await
        .expect("register user")
        .into_inner()
        .tokens
        .expect("tokens")
        .access_token
}

#[tokio::test(flavor = "multi_thread")]
async fn a_recipients_first_dm_for_an_approval_is_the_one_kept() -> anyhow::Result<()> {
    let f = restricted_fixture().await?;
    let mut client = ApprovalServiceClient::new(f.channel.clone());
    let (org, id) = approval(&f.db).await;
    let recipient = Uuid::now_v7();

    let first = client
        .record_approval_notification(service(record(&org, &id, recipient, "1700000000.000100")))
        .await?
        .into_inner();
    assert!(first.recorded);
    let stored = first.notification.expect("notification");
    assert_eq!(
        (
            stored.approval_id.as_str(),
            stored.recipient_user_id.as_str(),
            stored.slack_team_id.as_str(),
            stored.slack_channel.as_str(),
            stored.slack_ts.as_str(),
        ),
        (
            id.as_str(),
            recipient.to_string().as_str(),
            "T0001",
            "D0001",
            "1700000000.000100"
        )
    );

    let again = client
        .record_approval_notification(service(record(&org, &id, recipient, "1700000099.000200")))
        .await?
        .into_inner();
    assert!(!again.recorded);
    assert_eq!(again.notification.expect("notification"), stored);

    let events = sqlx::query_scalar!(
        "SELECT count(*) AS \"n!\" FROM es_events WHERE stream_id = $1",
        format!("forest-approval-notification-{id}/{recipient}"),
    )
    .fetch_one(&f.db)
    .await?;
    assert_eq!(events, 1);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn deliveries_list_by_approval_recipient_and_time() -> anyhow::Result<()> {
    let f = restricted_fixture().await?;
    let mut client = ApprovalServiceClient::new(f.channel.clone());
    let (org, a) = approval(&f.db).await;
    let b = format!("{}/policy/prod", Uuid::now_v7());
    sqlx::query!(
        r#"INSERT INTO approvals
               (id, organisation, project, intent_id, stage_id, environment, status,
                requested_at, stream_version, kind)
           VALUES ($1, $2, 'agent-gateway', $3, 'deploy-prod', 'prod', 'open', now(), 1, 'policy')"#,
        b,
        org,
        Uuid::now_v7(),
    )
    .execute(&f.db)
    .await?;
    let kasper = Uuid::now_v7();
    let other = Uuid::now_v7();
    for (approval, recipient, ts) in [(&a, kasper, "1.1"), (&b, kasper, "2.2"), (&a, other, "3.3")]
    {
        client
            .record_approval_notification(service(record(&org, approval, recipient, ts)))
            .await?;
    }

    let list = |req: ListApprovalNotificationsRequest| {
        let mut client = client.clone();
        async move {
            client
                .list_approval_notifications(service(req))
                .await
                .map(|r| {
                    r.into_inner()
                        .notifications
                        .into_iter()
                        .map(|n| n.slack_ts)
                        .collect::<Vec<_>>()
                })
        }
    };
    let base = ListApprovalNotificationsRequest {
        organisation: org.clone(),
        ..Default::default()
    };

    assert_eq!(list(base.clone()).await?, ["3.3", "2.2", "1.1"]);
    assert_eq!(
        list(ListApprovalNotificationsRequest {
            approval_id: a.clone(),
            ..base.clone()
        })
        .await?,
        ["3.3", "1.1"]
    );
    assert_eq!(
        list(ListApprovalNotificationsRequest {
            recipient_user_id: kasper.to_string(),
            ..base.clone()
        })
        .await?,
        ["2.2", "1.1"]
    );
    assert_eq!(
        list(ListApprovalNotificationsRequest {
            notified_since: (chrono::Utc::now() + chrono::Duration::minutes(1)).to_rfc3339(),
            ..base.clone()
        })
        .await?,
        Vec::<String>::new()
    );
    assert_eq!(
        list(ListApprovalNotificationsRequest {
            limit: 1,
            ..base.clone()
        })
        .await?,
        ["3.3"]
    );
    assert!(
        list(ListApprovalNotificationsRequest {
            organisation: format!("approval-dm-org-{}", Uuid::now_v7()),
            ..Default::default()
        })
        .await?
        .is_empty()
    );

    for bad in [
        ListApprovalNotificationsRequest {
            recipient_user_id: "nope".into(),
            ..base.clone()
        },
        ListApprovalNotificationsRequest {
            notified_since: "yesterday".into(),
            ..base.clone()
        },
        ListApprovalNotificationsRequest {
            limit: -1,
            ..base.clone()
        },
        ListApprovalNotificationsRequest::default(),
    ] {
        let refused = list(bad).await.expect_err("invalid request");
        assert_eq!(refused.code(), tonic::Code::InvalidArgument);
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn only_an_approval_of_the_named_organisation_takes_a_delivery() -> anyhow::Result<()> {
    let f = restricted_fixture().await?;
    let mut client = ApprovalServiceClient::new(f.channel.clone());
    let (org, id) = approval(&f.db).await;
    let (other_org, _) = approval(&f.db).await;

    for req in [
        record(&other_org, &id, Uuid::now_v7(), "1.1"),
        record(
            &org,
            &format!("{}/plan/plan-prod", Uuid::now_v7()),
            Uuid::now_v7(),
            "1.1",
        ),
    ] {
        let refused = client
            .record_approval_notification(service(req))
            .await
            .expect_err("unknown approval");
        assert_eq!(refused.code(), tonic::Code::NotFound);
    }

    let mut bad_recipient = record(&org, &id, Uuid::nil(), "1.1");
    bad_recipient.recipient_user_id = "kjuulh".into();
    let mut no_ts = record(&org, &id, Uuid::now_v7(), "");
    let mut long_channel = record(&org, &id, Uuid::now_v7(), "1.1");
    long_channel.slack_channel = "D".repeat(65);
    no_ts.slack_team_id = "T0001".into();
    for req in [bad_recipient, no_ts, long_channel] {
        let refused = client
            .record_approval_notification(service(req))
            .await
            .expect_err("invalid request");
        assert_eq!(refused.code(), tonic::Code::InvalidArgument);
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn people_neither_record_nor_read_deliveries() -> anyhow::Result<()> {
    let f = fixture().await?;
    let token = member_token(&f).await;
    let mut client = ApprovalServiceClient::new(f.channel.clone());
    let (org, id) = approval(&f.db).await;
    sqlx::query!(
        "INSERT INTO organisations (id, name) VALUES ($1, $2)",
        Uuid::now_v7(),
        org,
    )
    .execute(&f.db)
    .await?;

    let refused = client
        .record_approval_notification(authed(&token, record(&org, &id, Uuid::now_v7(), "1.1")))
        .await
        .expect_err("a user token");
    assert_eq!(refused.code(), tonic::Code::PermissionDenied);
    let refused = client
        .list_approval_notifications(authed(
            &token,
            ListApprovalNotificationsRequest {
                organisation: org,
                ..Default::default()
            },
        ))
        .await
        .expect_err("a user token");
    assert_eq!(refused.code(), tonic::Code::PermissionDenied);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn replaying_a_delivery_never_moves_it() -> anyhow::Result<()> {
    let f = fixture().await?;
    let (org, id) = approval(&f.db).await;
    let recipient = Uuid::now_v7();
    let event = |ts: &str| ApprovalNotificationEvent::Notified {
        organisation: org.clone(),
        approval_id: id.clone(),
        recipient_user_id: recipient,
        slack_team_id: "T0001".into(),
        slack_channel: "D0001".into(),
        slack_ts: ts.into(),
        at: chrono::Utc::now(),
    };
    let mut conn = f.db.acquire().await?;
    let apply = async |conn: &mut sqlx::PgConnection, stream_version, event| {
        ApprovalNotificationRows
            .handle(
                HandledEvent {
                    event,
                    recorded: Arc::new(RecordedEvent {
                        global_position: 0,
                        stream_id: format!(
                            "forest-approval-notification-{}",
                            stream_id(&id, recipient)
                        ),
                        stream_version,
                        event_type: String::new(),
                        data: serde_json::Value::Null,
                        metadata: serde_json::Value::Null,
                        transaction_id: 0,
                        created_at: chrono::Utc::now(),
                    }),
                },
                conn,
            )
            .await
    };
    apply(&mut conn, 1, event("1.1")).await?;
    apply(&mut conn, 1, event("2.2")).await?;
    apply(&mut conn, 0, event("3.3")).await?;

    let ts = sqlx::query_scalar!(
        "SELECT slack_ts FROM approval_notifications
          WHERE organisation = $1 AND approval_id = $2 AND recipient_user_id = $3",
        org,
        id,
        recipient,
    )
    .fetch_one(&f.db)
    .await?;
    assert_eq!(ts, "1.1");
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn racing_deliveries_keep_one_and_every_writer_sees_it() -> anyhow::Result<()> {
    let f = restricted_fixture().await?;
    let client = ApprovalServiceClient::new(f.channel.clone());
    let (org, id) = approval(&f.db).await;
    let recipient = Uuid::now_v7();

    let writers = (0..8).map(|n| {
        let mut client = client.clone();
        let req = record(&org, &id, recipient, &format!("{n}.1"));
        tokio::spawn(async move {
            client
                .record_approval_notification(service(req))
                .await
                .map(|r| r.into_inner())
        })
    });
    let mut results = Vec::new();
    for writer in writers.collect::<Vec<_>>() {
        results.push(writer.await??);
    }

    assert_eq!(results.iter().filter(|r| r.recorded).count(), 1);
    assert!(
        results
            .iter()
            .all(|r| r.notification == results[0].notification)
    );
    let events = sqlx::query_scalar!(
        "SELECT count(*) AS \"n!\" FROM es_events WHERE stream_id = $1",
        format!("forest-approval-notification-{id}/{recipient}"),
    )
    .fetch_one(&f.db)
    .await?;
    assert_eq!(events, 1);
    Ok(())
}
