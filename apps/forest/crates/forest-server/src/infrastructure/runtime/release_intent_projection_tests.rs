use std::{future::Future, time::Duration};

use mire::{Event, EventStore, ExpectedVersion};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::{ReleaseIntentProjection, registration};
use crate::{
    domains::release_intent_display::{CATEGORY, IntentKey, stream_id},
    observability::projection_freshness::ProjectionRegistry,
    persistence::{
        projections::release_intent_lookup::compare,
        repositories::release_intent_display_capture::capture,
    },
};

#[derive(Clone, Serialize, Deserialize, mire::EventData)]
#[mire(event_type = "forest-release-view.intent-display-changed")]
struct CaptureV1 {
    intent_id: Uuid,
    org_id: Uuid,
    project_id: Uuid,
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
async fn registration_exports_both_projection_signals_at_zero() {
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
    let worker = ReleaseIntentProjection {
        writer: writer.clone(),
        source: source.clone(),
        target: 7,
        activate: false,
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
    let release: Uuid = sqlx::query_scalar(
        "INSERT INTO release_states (release_intent_id,project_id,destination_id,artifact_id,stage_id)
         VALUES ($1,$2,$3,$4,'plan') RETURNING release_id",
    ).bind(intent).bind(project_id).bind(Uuid::new_v4()).bind(artifact).fetch_one(&pool).await.unwrap();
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
    let worker = ReleaseIntentProjection {
        writer: events.clone(),
        source: pool.clone(),
        target: 1,
        activate: true,
        registry: registry.clone(),
        runner_up: opentelemetry::global::meter("forest.projection.test")
            .u64_gauge("projection.test.up")
            .build(),
    };
    let stop = CancellationToken::new();
    let task = tokio::spawn({
        let stop = stop.clone();
        async move { worker.run_generations(stop).await }
    });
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
    until(|| async { registry.active(registration(1).name).is_some() }).await;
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
    scope.commit().await.unwrap();
    until(|| async {
        sqlx::query_scalar::<_, bool>("SELECT EXISTS(SELECT FROM forest_release_intent_summary WHERE generation=1 AND intent_id=$1 AND stream_version=2 AND status='FAILED')")
            .bind(intent).fetch_one(&pool).await.unwrap()
    }).await;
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
    stop.cancel();
    task.await.unwrap().unwrap();
}
