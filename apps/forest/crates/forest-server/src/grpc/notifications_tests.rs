use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio_stream::StreamExt;
use uuid::Uuid;

use super::*;

#[derive(Clone)]
struct FakeFeed {
    max_sequence_fails: bool,
    notifications: Arc<Mutex<Vec<NotificationRecord>>>,
    polls: Arc<Mutex<usize>>,
}

impl FakeFeed {
    fn new(existing: &[i64]) -> Self {
        Self {
            max_sequence_fails: false,
            notifications: Arc::new(Mutex::new(existing.iter().map(|s| record(*s)).collect())),
            polls: Arc::new(Mutex::new(0)),
        }
    }

    fn failing_cursor_read(existing: &[i64]) -> Self {
        Self {
            max_sequence_fails: true,
            ..Self::new(existing)
        }
    }

    fn notify(&self, sequence: i64) {
        self.notifications.lock().unwrap().push(record(sequence));
    }
}

#[async_trait::async_trait]
impl NotificationFeed for FakeFeed {
    async fn max_sequence(&self) -> anyhow::Result<i64> {
        if self.max_sequence_fails {
            anyhow::bail!("pool timed out while waiting for an open connection");
        }
        Ok(self
            .notifications
            .lock()
            .unwrap()
            .iter()
            .map(|n| n.sequence)
            .max()
            .unwrap_or(0))
    }

    async fn poll(
        &self,
        _audience: &Audience,
        after_sequence: i64,
        _organisation: Option<&str>,
        _project: Option<&str>,
    ) -> anyhow::Result<Vec<NotificationRecord>> {
        *self.polls.lock().unwrap() += 1;
        Ok(self
            .notifications
            .lock()
            .unwrap()
            .iter()
            .filter(|n| n.sequence > after_sequence)
            .cloned()
            .collect())
    }
}

fn record(sequence: i64) -> NotificationRecord {
    NotificationRecord {
        id: Uuid::now_v7(),
        sequence,
        notification_type: "RELEASE_SUCCEEDED".into(),
        title: format!("release {sequence}"),
        body: String::new(),
        organisation: "org".into(),
        project: "project".into(),
        release_context: Default::default(),
        created_at: chrono::Utc::now(),
    }
}

async fn listen(
    feed: FakeFeed,
) -> Result<ReceiverStream<Result<Notification, tonic::Status>>, tonic::Status> {
    start_listening(
        feed,
        Audience::Fleet(Uuid::now_v7()),
        None,
        None,
        Duration::from_millis(10),
    )
    .await
}

async fn next_title(stream: &mut ReceiverStream<Result<Notification, tonic::Status>>) -> String {
    tokio::time::timeout(Duration::from_secs(5), stream.next())
        .await
        .expect("a notification arrives")
        .expect("stream open")
        .expect("notification, not an error")
        .title
}

#[tokio::test]
async fn a_failed_cursor_read_refuses_the_listener_and_replays_nothing() {
    let feed = FakeFeed::failing_cursor_read(&[1, 2, 3]);

    let err = listen(feed.clone())
        .await
        .expect_err("a listener without a cursor is refused");

    assert_eq!(err.code(), tonic::Code::Unavailable, "{err:?}");
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(*feed.polls.lock().unwrap(), 0, "no notification was read");
}

#[tokio::test]
async fn a_listener_on_an_empty_table_receives_new_notifications() {
    let feed = FakeFeed::new(&[]);
    let mut stream = listen(feed.clone()).await.expect("listening");

    feed.notify(1);

    assert_eq!(next_title(&mut stream).await, "release 1");
}

#[tokio::test]
async fn a_listener_receives_only_notifications_created_after_it_connects() {
    let feed = FakeFeed::new(&[1, 2, 3]);
    let mut stream = listen(feed.clone()).await.expect("listening");

    feed.notify(4);

    assert_eq!(next_title(&mut stream).await, "release 4");
}
