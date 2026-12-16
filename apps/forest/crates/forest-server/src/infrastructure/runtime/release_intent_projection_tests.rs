use std::{future::Future, time::Duration};

use mire::{CommittedCursor, Event, EventStore, ExpectedVersion, WaitOutcome, lease};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use tokio_util::sync::CancellationToken;
use tracing::instrument::WithSubscriber;
use uuid::Uuid;

use forest_domain::releases::projection_settings::{Overrides, Snapshot, Values};
use forest_persistence::repositories::projection_settings::{
    ChangeError, PgProjectionSettings, ProjectionSettingsStore,
};

use super::{NAME, Readiness, Step, Worker, activate, registration};
use crate::{
    actor::Actor,
    domains::release_intent_display::{CATEGORY, IntentKey, stream_id},
    observability::projection_freshness::{Mode, ProjectionRegistry},
    persistence::{
        projections::release_intent_lookup::{compare, contains, list, read_detail, refresh},
        repositories::release_intent_display_capture::capture,
    },
    queries::get_release_intent::Scope,
};

#[derive(Clone, Serialize, Deserialize, mire::EventData)]
#[mire(event_type = "forest-release-view.intent-display-changed")]
struct CaptureV1 {
    intent_id: Uuid,
    org_id: Uuid,
    project_id: Uuid,
}

async fn change(
    store: &EventStore,
    expected_revision: i64,
    values: Values,
    reason: &str,
    actor: &Actor,
    request_id: Option<String>,
) -> Result<Snapshot, ChangeError> {
    PgProjectionSettings::new(store.clone())
        .change(expected_revision, values, reason, actor, request_id)
        .await
}

async fn until<F: Future<Output = bool>>(mut condition: impl FnMut() -> F) {
    tokio::time::timeout(Duration::from_secs(8), async {
        while !condition().await {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("release projection never reached the expected state");
}

#[tokio::test]
async fn projection_metrics_export_health_baselines_and_split_parity_outcomes() {
    use opentelemetry::{KeyValue, metrics::MeterProvider};
    use opentelemetry_sdk::metrics::{
        InMemoryMetricExporter, PeriodicReader, SdkMeterProvider,
        data::{AggregatedMetrics, MetricData},
    };

    let exporter = InMemoryMetricExporter::default();
    let provider = SdkMeterProvider::builder()
        .with_reader(
            PeriodicReader::builder(exporter.clone())
                .with_interval(Duration::from_secs(60))
                .build(),
        )
        .build();
    let meter = provider.meter("forest-server.projections");
    let source = PgPool::connect_lazy("postgresql://localhost/unused").unwrap();
    let writer = EventStore::new(source.clone());
    let worker = Worker {
        writer: writer.clone(),
        source: source.clone(),
        activation: Default::default(),
        overrides: Overrides::default(),
        registry: ProjectionRegistry::with_meter(meter.clone()),
        runner_up: meter.u64_gauge("forest.projection.runner_up").build(),
    };
    let reg = registration(7);
    let runner = mire::ProjectionRunner::builder(writer)
        .subscribe_transactional_batch(
            &reg.subscription,
            super::Refresh {
                generation: 7,
                source,
            },
        )
        .build();
    worker.register(&reg, runner.projection(&reg.subscription).unwrap());
    worker.registry.parity(reg.name, reg.generation, true);
    worker.registry.parity(reg.name, reg.generation, true);
    worker.registry.parity(reg.name, reg.generation, false);

    provider.force_flush().unwrap();
    let batch = exporter.get_finished_metrics().unwrap();
    let metrics = batch
        .iter()
        .flat_map(|resource| resource.scope_metrics())
        .flat_map(|scope| scope.metrics());
    let labels = [
        KeyValue::new("generation", 7_i64),
        KeyValue::new("projection", reg.name),
    ];
    let matches_labels = |actual: Vec<&KeyValue>| {
        actual.len() == labels.len() && labels.iter().all(|label| actual.contains(&label))
    };
    let mut runner_exported = false;
    let mut stalls_exported = false;
    let mut parity = std::collections::BTreeMap::new();
    for metric in metrics {
        match (metric.name(), metric.data()) {
            ("forest.projection.runner_up", AggregatedMetrics::U64(MetricData::Gauge(data))) => {
                runner_exported = data.data_points().any(|point| {
                    point.value() == 0 && matches_labels(point.attributes().collect())
                });
            }
            ("forest.projection.receipt_stalls", AggregatedMetrics::U64(MetricData::Sum(data))) => {
                stalls_exported = data.data_points().any(|point| {
                    point.value() == 0 && matches_labels(point.attributes().collect())
                });
            }
            ("forest.projection.parity_samples", AggregatedMetrics::U64(MetricData::Sum(data))) => {
                for point in data.data_points() {
                    let mut attributes = point.attributes().collect::<Vec<_>>();
                    let index = attributes
                        .iter()
                        .position(|label| label.key.as_str() == "outcome")
                        .unwrap();
                    let outcome = attributes.swap_remove(index).value.as_str().into_owned();
                    assert!(matches_labels(attributes));
                    parity.insert(outcome, point.value());
                }
            }
            _ => {}
        }
    }
    assert!(
        runner_exported,
        "runner availability must be known before sampling progress"
    );
    assert!(
        stalls_exported,
        "receipt counter must have a baseline before the first wait"
    );
    assert_eq!(parity, [("match".into(), 2), ("mismatch".into(), 1)].into());
}

#[sqlx::test(migrations = "./migrations")]
async fn release_projection_replays_b1_notices_backfills_legacy_and_tombstones(pool: PgPool) {
    let events = EventStore::new(pool.clone());
    events.migrate().await.unwrap();
    let org_id = Uuid::new_v4();
    sqlx::query("INSERT INTO organisations (id,name) VALUES ($1,'shadow-test')")
        .bind(org_id)
        .execute(&pool)
        .await
        .unwrap();
    let project_id: Uuid = sqlx::query_scalar(
        "INSERT INTO projects (organisation,project) VALUES ('shadow-test','p') RETURNING id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let artifact = Uuid::new_v4();
    let annotation: Uuid = sqlx::query_scalar(
        "INSERT INTO annotations (slug,artifact_id,metadata,source,context,project_id,ref)
         VALUES ('shadow-artifact',$1,'{}','{}','{}',$2,'{}') RETURNING id",
    )
    .bind(artifact)
    .bind(project_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    let intent = Uuid::new_v4();
    let legacy = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO release_intents (id,artifact,annotation_id,project_id,stages,stage_states)
         VALUES ($1,$3,$4,$5,'{\"plan\":{\"type\":\"plan\",\"environment\":\"prod\"}}',
                 '{\"plan\":{\"status\":\"ACTIVE\",\"approval_status\":\"AWAITING_APPROVAL\"}}'),
                ($2,$3,$4,$5,NULL,NULL)",
    )
    .bind(intent)
    .bind(legacy)
    .bind(artifact)
    .bind(annotation)
    .bind(project_id)
    .execute(&pool)
    .await
    .unwrap();
    let destination: Uuid = sqlx::query_scalar(
        "WITH env AS (
            INSERT INTO environments (organisation, name) VALUES ('shadow-test', 'prod') RETURNING id
         )
         INSERT INTO destinations (name, environment, organisation, type_organisation,
             type_name, type_version, metadata, environment_id)
         SELECT 'p', 'prod', 'shadow-test', 'forest', 'noop', 1, '{}', id FROM env RETURNING id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let release: Uuid = sqlx::query_scalar(
        "INSERT INTO release_states (release_intent_id,project_id,destination_id,artifact_id,stage_id)
         VALUES ($1,$2,$3,$4,'plan') RETURNING release_id",
    ).bind(intent).bind(project_id).bind(destination).bind(artifact).fetch_one(&pool).await.unwrap();
    sqlx::query("INSERT INTO release_events (release_id,event_type,payload) VALUES ($1,'release.requeued','{}')")
        .bind(release).execute(&pool).await.unwrap();
    sqlx::query("UPDATE release_intents SET stage_states=jsonb_set(stage_states, '{plan,release_ids}', to_jsonb($2::text[])) WHERE id=$1")
        .bind(intent).bind([release.to_string()]).execute(&pool).await.unwrap();
    events
        .append(
            &stream_id(intent),
            CATEGORY,
            ExpectedVersion::NoStream,
            &[Event::new(CaptureV1 {
                intent_id: intent,
                org_id,
                project_id,
            })],
        )
        .await
        .unwrap();

    let registry = ProjectionRegistry::default();
    let worker = Worker {
        writer: events.clone(),
        source: pool.clone(),
        activation: Default::default(),
        overrides: Overrides::default(),
        registry: registry.clone(),
        runner_up: opentelemetry::global::meter("forest.projection.test")
            .u64_gauge("projection.test.up")
            .build(),
    };
    let sampler = worker.clone();
    let stop = CancellationToken::new();
    let task = tokio::spawn({
        let stop = stop.clone();
        async move { worker.supervise(None, stop).await }
    });
    let actor = Actor::ServiceAccount {
        service_account_id: Uuid::nil(),
    };
    let shadow = Values {
        generation: Some(1),
        strong_reads: true,
        activate: false,
    };
    let revision = change(
        &events,
        0,
        shadow,
        "exercise backfill without NATS",
        &actor,
        None,
    )
    .await
    .unwrap()
    .revision;
    until(|| async {
        sqlx::query_scalar::<_, bool>("SELECT EXISTS(SELECT FROM forest_release_projection_generation WHERE generation=1 AND ready_at IS NOT NULL)")
            .fetch_one(&pool).await.unwrap()
    }).await;
    let key = IntentKey {
        intent_id: intent,
        org_id,
        project_id,
    };
    assert_eq!(compare(&pool, 1, key).await.unwrap(), Some(true));
    let old: (i64, Option<i64>) = sqlx::query_as("SELECT stream_version,source_position FROM forest_release_intent_summary WHERE generation=1 AND intent_id=$1")
        .bind(legacy).fetch_one(&pool).await.unwrap();
    assert_eq!(old, (0, None));
    registry.parity(registration(1).name, 1, true);
    let active = Values {
        strong_reads: false,
        activate: true,
        ..shadow
    };
    let active_revision = change(
        &events,
        revision,
        active,
        "serve parity-tested reads",
        &actor,
        None,
    )
    .await
    .unwrap()
    .revision;
    assert!(
        !activate(&pool, 1, revision, Overrides::default(), async {
            panic!("a stale revision is refused before readiness is read")
        })
        .await
        .unwrap()
    );
    until(|| async { registry.active(registration(1).name).is_some() }).await;
    let replica_pool = sqlx::postgres::PgPoolOptions::new()
        .connect_with(pool.connect_options().as_ref().clone())
        .await
        .unwrap();
    let replica = ProjectionRegistry::default();
    let replica_task = tokio::spawn({
        let worker = Worker {
            writer: EventStore::new(replica_pool.clone()),
            registry: replica.clone(),
            activation: Default::default(),
            ..sampler.clone()
        };
        let stop = stop.child_token();
        async move { worker.supervise(None, stop).await }
    });
    until(|| async { replica.active(registration(1).name).is_some() }).await;
    replica_pool.close().await;
    until(|| async { replica.active(registration(1).name).is_none() }).await;
    assert!(registry.active(registration(1).name).is_some());
    struct LogWriter(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);
    impl std::io::Write for LogWriter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().write(buf)
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let logs = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let subscriber = tracing_subscriber::fmt()
        .without_time()
        .with_ansi(false)
        .with_writer({
            let logs = logs.clone();
            move || LogWriter(logs.clone())
        })
        .finish();
    let (_, handle) = registry.active(registration(1).name).unwrap();
    async {
        let mut observed = None;
        for _ in 0..2 {
            sampler
                .advance_readiness(&registration(1), &handle, &mut observed)
                .await
                .unwrap();
        }
    }
    .with_subscriber(subscriber)
    .await;
    {
        let logs = logs.lock().unwrap();
        let logs = std::str::from_utf8(&logs).unwrap();
        let state: Vec<_> = logs
            .lines()
            .filter(|line| line.contains("release projection generation state"))
            .collect();
        assert_eq!(
            state.len(),
            1,
            "stable observations must not repeat: {logs}"
        );
        for field in [
            "generation=1",
            "scan_complete=true",
            "ready_at=Some",
            "active=true",
            "covered",
        ] {
            assert!(state[0].contains(field), "missing {field}: {logs}");
        }
    }
    let owner = Scope {
        org_id,
        organisation: "shadow-test".into(),
        project: Some(project_id),
    };
    let attempts = list(&pool, 1, &owner, Some(artifact), None, 2)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(attempts.len(), 2);
    let detail = read_detail(&pool, 1, &owner, intent, Some(None), Some(None), 2)
        .await
        .unwrap()
        .expect("projected detail");
    let stage =
        forest_grpc_interface::PipelineStageState::from(detail.stages.into_iter().next().unwrap());
    assert_eq!(stage.approval_status.as_deref(), Some("AWAITING_APPROVAL"));
    assert_eq!(detail.steps[0].release_id, release);
    assert_eq!(detail.steps[0].retry_count, Some(1));
    let foreign = Scope {
        org_id: Uuid::new_v4(),
        organisation: owner.organisation.clone(),
        project: Some(project_id),
    };
    assert!(
        read_detail(&pool, 1, &foreign, intent, Some(None), Some(None), 2)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        list(&pool, 1, &foreign, Some(artifact), None, 2)
            .await
            .unwrap()
            .unwrap()
            .is_empty()
    );
    assert!(
        list(&pool, 2, &owner, Some(artifact), None, 2)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        contains(
            &pool,
            1,
            IntentKey {
                intent_id: legacy,
                ..key
            },
            0
        )
        .await
        .unwrap()
    );
    assert!(!contains(&pool, 1, key, 2).await.unwrap());
    assert_eq!(
        sqlx::query_scalar::<_, i32>(
            "SELECT retry_count FROM forest_release_step WHERE generation=1 AND release_id=$1"
        )
        .bind(release)
        .fetch_one(&pool)
        .await
        .unwrap(),
        1
    );
    assert_eq!(
        sqlx::query_scalar::<_, Vec<String>>("SELECT release_ids FROM forest_release_stage WHERE generation=1 AND intent_id=$1 AND stage_id='plan'")
            .bind(intent).fetch_one(&pool).await.unwrap(),
        [release.to_string()],
    );

    let mut scope = events.begin_transaction().await.unwrap();
    sqlx::query("UPDATE release_intents SET status='FAILED' WHERE id=$1")
        .bind(intent)
        .execute(&mut **scope.tx())
        .await
        .unwrap();
    capture(&mut scope, &[intent]).await.unwrap();
    let committed = scope.commit().await.unwrap();
    let (_, projection) = registry.active(registration(1).name).unwrap();
    let receipt = committed.events.last().unwrap();
    assert_eq!(
        projection
            .wait_for(
                receipt.into(),
                tokio::time::Instant::now() + Duration::from_secs(4)
            )
            .await
            .unwrap(),
        WaitOutcome::Applied
    );
    assert!(
        contains(&pool, 1, key, receipt.stream_version)
            .await
            .unwrap()
    );
    let detail = read_detail(&pool, 1, &owner, intent, None, None, 2)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(detail.intent.status, "FAILED");
    assert_eq!(compare(&pool, 1, key).await.unwrap(), Some(true));

    let mut scope = events.begin_transaction().await.unwrap();
    scope
        .append(
            &stream_id(intent),
            CATEGORY,
            ExpectedVersion::Any,
            &[Event::new(CaptureV1 {
                intent_id: intent,
                org_id,
                project_id,
            })],
        )
        .await
        .unwrap();
    sqlx::query("DELETE FROM release_events WHERE release_id=$1")
        .bind(release)
        .execute(&mut **scope.tx())
        .await
        .unwrap();
    sqlx::query("DELETE FROM release_states WHERE release_id=$1")
        .bind(release)
        .execute(&mut **scope.tx())
        .await
        .unwrap();
    sqlx::query("DELETE FROM release_intents WHERE id=$1")
        .bind(intent)
        .execute(&mut **scope.tx())
        .await
        .unwrap();
    scope.commit().await.unwrap();
    until(|| async {
        sqlx::query_scalar::<_, bool>("SELECT EXISTS(SELECT FROM forest_release_intent_summary WHERE generation=1 AND intent_id=$1 AND stream_version=3 AND tombstoned)")
            .bind(intent).fetch_one(&pool).await.unwrap()
    }).await;
    let children: i64 = sqlx::query_scalar("SELECT (SELECT count(*) FROM forest_release_stage WHERE intent_id=$1) + (SELECT count(*) FROM forest_release_step WHERE intent_id=$1)")
        .bind(intent).fetch_one(&pool).await.unwrap();
    assert_eq!(children, 0);
    change(
        &events,
        active_revision,
        Values::default(),
        "rollback to authoritative",
        &actor,
        None,
    )
    .await
    .unwrap();
    until(|| async { registry.active(registration(1).name).is_none() }).await;
    stop.cancel();
    task.await.unwrap();
    replica_task.await.unwrap();

    use crate::{
        domains::release_intent_display::DisplayNotice,
        queries::get_release_intent::{ReceiptWait, wait_for_receipt},
    };
    let mut pending = Vec::new();
    for generation in [2, 3] {
        let mut tx = events.begin_transaction().await.unwrap();
        tx.append(
            &format!("{CATEGORY}-barrier-{generation}"),
            CATEGORY,
            ExpectedVersion::NoStream,
            &[Event::new(DisplayNotice::GenerationBarrier { generation })],
        )
        .await
        .unwrap();
        pending.push(CommittedCursor::from(&tx.commit().await.unwrap().events[0]));
    }
    assert_eq!(
        wait_for_receipt(&projection, receipt.into(), Duration::from_millis(250))
            .await
            .unwrap(),
        ReceiptWait::Applied,
    );
    assert_eq!(
        wait_for_receipt(&projection, pending[1], Duration::from_millis(250))
            .await
            .unwrap(),
        ReceiptWait::Stalled,
    );

    let subscription = registration(1).subscription;
    let lease::AcquireOutcome::Acquired { fence_token } = lease::try_acquire(
        &pool,
        &subscription,
        "advancing-test",
        Duration::from_secs(3),
    )
    .await
    .unwrap() else {
        panic!("stopped runner must have released its lease");
    };
    let (result, ()) = tokio::join!(
        wait_for_receipt(&projection, pending[1], Duration::from_millis(650)),
        async {
            tokio::time::sleep(Duration::from_millis(200)).await;
            assert!(
                lease::checkpoint(
                    &pool,
                    &subscription,
                    fence_token,
                    pending[0].global_position,
                    pending[0].transaction_id,
                )
                .await
                .unwrap()
            );
        },
    );
    assert_eq!(result.unwrap(), ReceiptWait::TimedOut);
}

fn test_worker(pool: &PgPool, overrides: Overrides, registry: &ProjectionRegistry) -> Worker {
    Worker {
        writer: EventStore::new(pool.clone()),
        source: pool.clone(),
        activation: Default::default(),
        overrides,
        registry: registry.clone(),
        runner_up: opentelemetry::global::meter("forest.projection.test")
            .u64_gauge("projection.test.up")
            .build(),
    }
}

async fn generations(pool: &PgPool) -> Vec<(i64, bool)> {
    sqlx::query_as(
        "SELECT generation, active FROM forest_release_projection_generation ORDER BY generation",
    )
    .fetch_all(pool)
    .await
    .unwrap()
}

#[sqlx::test(migrations = "./migrations")]
async fn with_no_settings_and_no_flags_nothing_runs_and_nothing_is_forced(pool: PgPool) {
    EventStore::new(pool.clone()).migrate().await.unwrap();
    let registry = ProjectionRegistry::default();
    let stop = CancellationToken::new();
    let task = tokio::spawn({
        let worker = test_worker(&pool, Overrides::default(), &registry);
        let stop = stop.clone();
        async move { worker.supervise(None, stop).await }
    });
    until(|| async { !registry.strong() }).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(generations(&pool).await.is_empty());
    assert!(registry.active(NAME).is_none());
    stop.cancel();
    task.await.unwrap();
}

#[sqlx::test(migrations = "./migrations")]
async fn with_no_settings_the_environment_activates_and_a_rebuild_keeps_the_active_generation_serving(
    pool: PgPool,
) {
    EventStore::new(pool.clone()).migrate().await.unwrap();
    let registry = ProjectionRegistry::default();
    let activate = Overrides {
        generation: Some(1),
        activate: Some(true),
        ..Overrides::default()
    };
    let stop = CancellationToken::new();
    let task = tokio::spawn({
        let worker = test_worker(&pool, activate, &registry);
        let stop = stop.clone();
        async move { worker.supervise(None, stop).await }
    });
    until(|| async {
        sqlx::query_scalar::<_, bool>("SELECT EXISTS(SELECT FROM forest_release_projection_generation WHERE generation=1 AND ready_at IS NOT NULL)")
            .fetch_one(&pool).await.unwrap()
    })
    .await;
    registry.parity(NAME, 1, true);
    until(|| async { registry.is_active_generation(NAME, 1) }).await;
    assert!(
        !registry.strong(),
        "unset strong reads serve, as the env-only path did"
    );
    stop.cancel();
    task.await.unwrap();

    let rebuilt = ProjectionRegistry::default();
    let rebuild = Overrides {
        generation: Some(2),
        ..Overrides::default()
    };
    let stop = CancellationToken::new();
    let task = tokio::spawn({
        let worker = test_worker(&pool, rebuild, &rebuilt);
        let stop = stop.clone();
        async move { worker.supervise(None, stop).await }
    });
    until(|| async { rebuilt.is_active_generation(NAME, 1) }).await;
    until(|| async {
        sqlx::query_scalar::<_, bool>("SELECT EXISTS(SELECT FROM forest_release_projection_generation WHERE generation=2 AND ready_at IS NOT NULL)")
            .fetch_one(&pool).await.unwrap()
    })
    .await;
    rebuilt.parity(NAME, 2, true);
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(
        generations(&pool).await,
        [(1, true), (2, false)],
        "a rebuild without _ACTIVATE leaves the active pointer where it was"
    );
    assert!(rebuilt.is_active_generation(NAME, 1));
    stop.cancel();
    task.await.unwrap();
}

#[test]
fn a_generation_serves_and_cuts_over_only_while_its_checkpoint_covers_the_barrier() {
    let ready = Readiness {
        mode: Mode::Shadow,
        sampled: true,
        ready_at: true,
        scan_complete: true,
        covers_barrier: true,
    };
    assert_eq!(
        ready.step(),
        Step {
            mark_ready: false,
            may_cut_over: true,
            advertise: true,
        }
    );
    let behind = Readiness {
        covers_barrier: false,
        ..ready
    };
    assert!(
        !behind.step().may_cut_over,
        "ready_at alone does not allow a cutover"
    );
    assert!(
        !Readiness {
            mode: Mode::Active,
            ..behind
        }
        .step()
        .advertise,
        "an active generation behind its barrier is not advertised"
    );
    assert!(
        Readiness {
            mode: Mode::Active,
            ..ready
        }
        .step()
        .advertise
    );
    assert!(
        !Readiness {
            mode: Mode::Active,
            sampled: false,
            ..ready
        }
        .step()
        .advertise
    );
    assert_eq!(
        Readiness {
            mode: Mode::Building,
            ready_at: false,
            ..ready
        }
        .step(),
        Step {
            mark_ready: true,
            may_cut_over: false,
            advertise: true,
        }
    );
    assert!(
        !Readiness {
            scan_complete: false,
            ..ready
        }
        .step()
        .may_cut_over
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn a_sample_gone_stale_before_the_lock_leaves_the_active_pointer_where_it_was(pool: PgPool) {
    EventStore::new(pool.clone()).migrate().await.unwrap();
    sqlx::query(
        "INSERT INTO forest_release_projection_generation
             (generation, subscription_id, scan_complete, barrier_xid, barrier_position,
              ready_at, active)
         SELECT g, 'test-' || g, true, pg_current_xact_id(), 10 * g, clock_timestamp(), g = 1
         FROM generate_series(1, 2) AS g",
    )
    .execute(&pool)
    .await
    .unwrap();
    let barrier: CommittedCursor = {
        let (xid, position): (String, i64) = sqlx::query_as(
            "SELECT barrier_xid::text, barrier_position FROM forest_release_projection_generation
             WHERE generation = 2",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        CommittedCursor {
            transaction_id: xid.parse().unwrap(),
            global_position: position,
        }
    };
    let behind = CommittedCursor {
        transaction_id: "1".parse().unwrap(),
        global_position: 1,
    };
    let env = Overrides {
        generation: Some(2),
        activate: Some(true),
        ..Overrides::default()
    };

    for checkpoint in [Some(behind), None] {
        assert!(
            !activate(&pool, 2, 0, env, async move { Ok(checkpoint) })
                .await
                .unwrap(),
            "the checkpoint read after the lock no longer covers the barrier"
        );
        assert_eq!(generations(&pool).await, [(1, true), (2, false)]);
    }
    assert!(
        activate(&pool, 2, 0, env, async move { Ok(Some(barrier)) })
            .await
            .unwrap()
    );
    assert_eq!(generations(&pool).await, [(1, false), (2, true)]);
}

#[sqlx::test(migrations = "./migrations")]
async fn a_live_validation_projects_without_breaking_the_display_read_model(pool: PgPool) {
    EventStore::new(pool.clone()).migrate().await.unwrap();
    sqlx::query("INSERT INTO forest_release_projection_generation (generation, subscription_id) VALUES (1, 'validation-test')")
        .execute(&pool)
        .await
        .unwrap();
    let org_id = Uuid::new_v4();
    sqlx::query("INSERT INTO organisations (id, name) VALUES ($1, 'validation-projection')")
        .bind(org_id)
        .execute(&pool)
        .await
        .unwrap();
    let project_id: Uuid = sqlx::query_scalar(
        "INSERT INTO projects (organisation, project) VALUES ('validation-projection', 'p') RETURNING id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let artifact_id = Uuid::new_v4();
    let annotation_id: Uuid = sqlx::query_scalar(
        "INSERT INTO annotations (slug, artifact_id, metadata, source, context, project_id, ref)
         VALUES ('validation-projection', $1, '{}', '{}', '{}', $2, '{}') RETURNING id",
    )
    .bind(artifact_id)
    .bind(project_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    let destination_id: Uuid = sqlx::query_scalar(
        "WITH env AS (
             INSERT INTO environments (organisation, name) VALUES ('validation-projection', 'prod') RETURNING id
         )
         INSERT INTO destinations (name, environment, organisation, type_organisation,
             type_name, type_version, metadata, environment_id)
         SELECT 'p', 'prod', 'validation-projection', 'forest', 'terraform', 1, '{}', id FROM env RETURNING id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let intent_id: Uuid = sqlx::query_scalar(
        "INSERT INTO release_intents (artifact, annotation_id, project_id) VALUES ($1, $2, $3) RETURNING id",
    )
    .bind(artifact_id)
    .bind(annotation_id)
    .bind(project_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    let release_id: Uuid = sqlx::query_scalar(
        "INSERT INTO release_states
             (release_intent_id, project_id, destination_id, artifact_id, status, mode, runner_id, last_heartbeat_at)
         VALUES ($1, $2, $3, $4, 'VALIDATING', 'validate', 'validation', now())
         RETURNING release_id",
    )
    .bind(intent_id)
    .bind(project_id)
    .bind(destination_id)
    .bind(artifact_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    let key = IntentKey {
        intent_id,
        org_id,
        project_id,
    };
    let mut conn = pool.acquire().await.unwrap();
    refresh(1, &pool, &mut conn, [key]).await.unwrap();
    drop(conn);
    let projected_status: String = sqlx::query_scalar(
        "SELECT status FROM forest_release_step WHERE generation = 1 AND intent_id = $1 AND release_id = $2",
    )
    .bind(intent_id)
    .bind(release_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(projected_status, "RUNNING");
    let active: bool = sqlx::query_scalar(
        "SELECT active FROM forest_release_intent_summary WHERE generation = 1 AND intent_id = $1",
    )
    .bind(intent_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(active);
    assert_eq!(compare(&pool, 1, key).await.unwrap(), Some(true));
}
