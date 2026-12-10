use std::collections::HashSet;
use std::time::Duration;

use chrono::Utc;
use forage_core::integrations::event_sink::delivery::{
    ClaimedDelivery, EventDeliveryStatus, EventDeliveryStore,
};
use forage_core::integrations::event_sink::delivery_domain::{AttemptResult, DeliveryState};
use forage_core::integrations::event_sink::{EventFilters, IntegrationEventRecord, fixture_event};
use forage_core::integrations::{
    CreateIntegrationInput, IntegrationConfig, IntegrationStore, IntegrationType,
};
use forage_db::{PgEventDeliveryStore, PgIntegrationStore};
use mire::Aggregate;

static MIGRATED: tokio::sync::OnceCell<()> = tokio::sync::OnceCell::const_new();
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

struct Fixture {
    _serial: tokio::sync::MutexGuard<'static, ()>,
    pool: sqlx::PgPool,
    store: PgEventDeliveryStore,
    integration_id: String,
    event: IntegrationEventRecord,
}

async fn fixture() -> Option<Fixture> {
    let url = std::env::var("FORAGE_TEST_DATABASE_URL").ok()?;
    let serial = SERIAL.lock().await;
    MIGRATED
        .get_or_init(|| async {
            let pool = sqlx::PgPool::connect(&url).await.expect("connect");
            forage_db::migrate(&pool).await.expect("migrate");
            forage_db::event_store(&pool).await.expect("event store");
            pool.close().await;
        })
        .await;
    let pool = sqlx::PgPool::connect(&url).await.expect("connect");
    let events = mire::EventStore::new(pool.clone());
    let org = format!("org-{}", uuid::Uuid::new_v4());
    let integration = integration_store(&pool)
        .create_integration(&CreateIntegrationInput {
            organisation: org.clone(),
            integration_type: IntegrationType::EventSink,
            name: "sink".into(),
            config: IntegrationConfig::EventSink {
                sink: "dash0".into(),
                mapping: "()".into(),
                filters: EventFilters::default(),
                credential: None,
            },
            created_by: "u".into(),
        })
        .await
        .expect("integration");
    let mut event = fixture_event(&org);
    event.id = uuid::Uuid::new_v4().to_string();
    Some(Fixture {
        _serial: serial,
        store: PgEventDeliveryStore::new(pool.clone(), events),
        pool,
        integration_id: integration.id,
        event,
    })
}

fn integration_store(pool: &sqlx::PgPool) -> PgIntegrationStore {
    PgIntegrationStore::new(
        pool.clone(),
        forage_db::IntegrationKeys::new(
            forage_db::Sealer::Local(
                forage_db::LocalKey::from_config(b"test-integration-key-0123456789abcdef").unwrap(),
            ),
            None,
            None,
        ),
    )
}

macro_rules! fixture_or_skip {
    () => {
        match fixture().await {
            Some(f) => f,
            None => {
                eprintln!("FORAGE_TEST_DATABASE_URL not set; skipping");
                return;
            }
        }
    };
}

impl Fixture {
    async fn enqueue(&self) -> usize {
        self.store
            .enqueue(&self.event, std::slice::from_ref(&self.integration_id))
            .await
            .expect("enqueue")
    }

    async fn claim(&self, lease: Duration) -> Vec<ClaimedDelivery> {
        let claimed = self.store.claim_due(1_000, lease).await.expect("claim");
        claimed
            .into_iter()
            .filter(|c| c.delivery.integration_id == self.integration_id)
            .collect()
    }

    async fn row(&self) -> forage_core::integrations::event_sink::delivery::EventDelivery {
        self.store
            .list_deliveries(&self.integration_id, 10)
            .await
            .expect("list")
            .remove(0)
    }
}

#[tokio::test]
async fn a_replayed_event_enqueues_nothing() {
    let f = fixture_or_skip!();

    assert_eq!(f.enqueue().await, 1);
    assert_eq!(f.enqueue().await, 0);
    assert_eq!(
        f.store
            .list_deliveries(&f.integration_id, 10)
            .await
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn two_claimers_never_get_the_same_delivery() {
    let f = fixture_or_skip!();
    let ids: Vec<String> = (0..10).map(|_| f.integration_id.clone()).collect();
    for _ in 0..10 {
        let mut event = f.event.clone();
        event.id = uuid::Uuid::new_v4().to_string();
        f.store.enqueue(&event, &ids[..1]).await.unwrap();
    }

    let (a, b) = tokio::join!(
        f.store.claim_due(1_000, Duration::from_secs(60)),
        f.store.claim_due(1_000, Duration::from_secs(60))
    );
    let mine = |c: Vec<ClaimedDelivery>| -> Vec<String> {
        c.into_iter()
            .filter(|c| c.delivery.integration_id == f.integration_id)
            .map(|c| c.delivery.id)
            .collect()
    };
    let (a, b) = (mine(a.unwrap()), mine(b.unwrap()));

    let all: HashSet<_> = a.iter().chain(b.iter()).collect();
    assert_eq!(
        all.len(),
        a.len() + b.len(),
        "no delivery was claimed twice"
    );
    assert_eq!(all.len(), 10);
}

#[tokio::test]
async fn an_expired_lease_is_claimed_again_with_a_higher_attempt() {
    let f = fixture_or_skip!();
    f.enqueue().await;

    let first = f.claim(Duration::from_millis(50)).await.remove(0);
    assert!(f.claim(Duration::from_secs(60)).await.is_empty(), "leased");
    tokio::time::sleep(Duration::from_millis(100)).await;
    let second = f.claim(Duration::from_secs(60)).await.remove(0);

    assert_eq!((first.attempt, second.attempt), (1, 2));
    assert_ne!(first.lease_token, second.lease_token);
}

#[tokio::test]
async fn an_outcome_from_a_lease_taken_over_is_rejected() {
    let f = fixture_or_skip!();
    f.enqueue().await;
    let stale = f.claim(Duration::from_millis(50)).await.remove(0);
    tokio::time::sleep(Duration::from_millis(100)).await;
    let current = f.claim(Duration::from_secs(60)).await.remove(0);

    let delivered = AttemptResult::Delivered { status_code: 200 };
    assert!(
        !f.store
            .record_attempt(&stale, delivered.clone(), Utc::now())
            .await
            .unwrap()
    );
    assert_eq!(f.row().await.status, EventDeliveryStatus::Pending);

    assert!(
        f.store
            .record_attempt(&current, delivered, Utc::now())
            .await
            .unwrap()
    );
    let row = f.row().await;
    assert_eq!(row.status, EventDeliveryStatus::Delivered);
    assert_eq!(row.attempts, 2);
}

#[tokio::test]
async fn a_failed_delivery_is_resent_and_a_pending_one_is_not() {
    let f = fixture_or_skip!();
    f.enqueue().await;
    let claim = f.claim(Duration::from_secs(60)).await.remove(0);
    assert!(
        f.store
            .resend(&f.integration_id, &claim.delivery.id, "alice")
            .await
            .is_err()
    );

    let failed = AttemptResult::Failed {
        status_code: Some(401),
        reason: "sink answered 401".into(),
    };
    f.store
        .record_attempt(&claim, failed, Utc::now())
        .await
        .unwrap();
    f.store
        .resend(&f.integration_id, &claim.delivery.id, "alice")
        .await
        .expect("resend");

    let again = f.claim(Duration::from_secs(60)).await.remove(0);
    assert_eq!(again.attempt, 1, "a resend starts a fresh claim budget");
    assert_eq!(f.row().await.status, EventDeliveryStatus::Pending);
}

#[tokio::test]
async fn another_integrations_delivery_cannot_be_resent() {
    let f = fixture_or_skip!();
    f.enqueue().await;
    let claim = f.claim(Duration::from_secs(60)).await.remove(0);
    f.store
        .record_attempt(&claim, AttemptResult::Skipped, Utc::now())
        .await
        .unwrap();

    let other = uuid::Uuid::new_v4().to_string();
    assert!(
        f.store
            .resend(&other, &claim.delivery.id, "mallory")
            .await
            .is_err()
    );
}

#[tokio::test]
async fn an_older_state_never_moves_the_read_model_backwards() {
    let f = fixture_or_skip!();
    f.enqueue().await;
    let claim = f.claim(Duration::from_secs(60)).await.remove(0);
    f.store
        .record_attempt(
            &claim,
            AttemptResult::Delivered { status_code: 202 },
            Utc::now(),
        )
        .await
        .unwrap();

    let mut stale = DeliveryState::default();
    stale.apply(
        &forage_core::integrations::event_sink::delivery_domain::DeliveryEvent::Enqueued {
            delivery_id: claim.delivery.id.clone(),
            organisation: f.event.organisation.clone(),
            integration_id: f.integration_id.clone(),
            event_id: f.event.id.clone(),
            event_type: f.event.event_type.clone(),
            payload: f.event.payload.clone(),
            is_test: false,
            at: Utc::now(),
        },
    );
    let mut conn = f.pool.acquire().await.unwrap();
    forage_db::project_event_delivery(&stale, 1, &mut conn)
        .await
        .unwrap();
    forage_db::project_event_delivery(&stale, 1, &mut conn)
        .await
        .unwrap();

    assert_eq!(f.row().await.status, EventDeliveryStatus::Delivered);
}

#[tokio::test]
async fn terminal_deliveries_past_retention_leave_the_read_model() {
    let f = fixture_or_skip!();
    f.enqueue().await;
    let claim = f.claim(Duration::from_secs(60)).await.remove(0);
    f.store
        .record_attempt(&claim, AttemptResult::Skipped, Utc::now())
        .await
        .unwrap();
    sqlx::query(
        "UPDATE event_deliveries SET updated_at = now() - interval '40 days' WHERE id = $1",
    )
    .bind(uuid::Uuid::parse_str(&claim.delivery.id).unwrap())
    .execute(&f.pool)
    .await
    .unwrap();

    assert!(
        f.store
            .prune_terminal(Duration::from_secs(30 * 24 * 3600))
            .await
            .unwrap()
            >= 1
    );
    assert!(
        f.store
            .list_deliveries(&f.integration_id, 10)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn a_forest_sink_with_no_stored_integration_row_gets_deliveries() {
    let f = fixture_or_skip!();
    let forest_sink = uuid::Uuid::now_v7().to_string();

    let n = f
        .store
        .enqueue(&f.event, std::slice::from_ref(&forest_sink))
        .await
        .expect("enqueue without an integrations row");

    assert_eq!(n, 1);
    assert_eq!(f.store.list_deliveries(&forest_sink, 10).await.unwrap().len(), 1);
}

#[tokio::test]
async fn a_stored_event_sink_is_listed_for_moving_until_it_is_marked() {
    let f = fixture_or_skip!();
    let store = integration_store(&f.pool);

    let unmoved = store.list_unmoved_event_sinks().await.unwrap();
    assert!(unmoved.iter().any(|i| i.id == f.integration_id));
    assert!(unmoved.iter().all(|i| i.integration_type == IntegrationType::EventSink));

    store.mark_event_sink_moved(&f.integration_id).await.unwrap();
    store.mark_event_sink_moved(&f.integration_id).await.unwrap();

    let unmoved = store.list_unmoved_event_sinks().await.unwrap();
    assert!(!unmoved.iter().any(|i| i.id == f.integration_id));
    f.enqueue().await;
    assert_eq!(f.row().await.integration_id, f.integration_id, "history stays attached");
}
