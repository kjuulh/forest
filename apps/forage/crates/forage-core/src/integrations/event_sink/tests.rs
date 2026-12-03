use std::collections::HashMap;
use std::time::Duration;

use chrono::{TimeZone, Utc};
use serde_json::{Value, json};

use super::delivery::*;
use super::mapping::{self, MappingOutcome};
use super::otlp;
use super::secrets::*;
use super::*;
use crate::integrations::{Integration, IntegrationConfig, IntegrationType};

fn deployment_event(kind: &str) -> Value {
    json!({
        "schema": "forest.integration_event.v1",
        "id": "0193a1b2-0000-7000-8000-000000000001",
        "type": kind,
        "occurred_at": "2026-12-02T10:39:33Z",
        "organisation": "understory",
        "project": "understory-agent",
        "environment": "dev",
        "destination": { "name": "dev/eu-west-1/ecs", "type": "forest/terraform@1" },
        "release": {
            "id": "rel-1", "intent_id": "intent-1", "slug": "brave-otter",
            "artifact_id": "art-1",
            "started_at": "2026-12-02T10:38:13Z", "completed_at": "2026-12-02T10:39:33Z"
        },
        "version": "main-1a2b3c4",
        "revision": {
            "commit_sha": "1a2b3c4d", "branch": "main",
            "repo_url": "https://github.com/understory-io/understory-agent",
            "commit_message": "feat: things"
        },
        "actor": { "username": "ci" },
        "error": if kind == "deployment.failed" { json!("apply failed") } else { Value::Null },
        "changes": { "kind": "rollout", "resources": [] }
    })
}

#[test]
fn filters_parse_from_comma_separated_text_and_render_back() {
    let f = EventFilters::from_text(" understory-agent, ,api ", "dev", "deployment.*");
    assert_eq!(f.projects, vec!["understory-agent", "api"]);
    assert_eq!(f.projects_text(), "understory-agent, api");
}

const SINKS: &str = r#"[{
    "name": "dash0-dev", "kind": "otlp_logs",
    "endpoint": "https://ingress.eu-west-1.aws.dash0.com/v1/logs",
    "headers": {"Dash0-Dataset": "default"},
    "auth": {"scheme": "bearer"},
    "organisations": ["understory"]
}]"#;

#[test]
fn sinks_parse_and_are_offered_only_to_listed_organisations() {
    let reg = SinkRegistry::parse(SINKS).unwrap();
    assert_eq!(reg.for_org("understory").len(), 1);
    assert!(reg.for_org("other").is_empty());
    assert!(reg.get("understory", "dash0-dev").is_some());
    assert!(reg.get("other", "dash0-dev").is_none());
    let sink = reg.get("understory", "dash0-dev").unwrap();
    assert_eq!(sink.kind, SinkKind::OtlpLogs);
    let auth = sink.auth.as_ref().unwrap();
    assert_eq!(auth.header_name(), "Authorization");
    assert_eq!(auth.header_value("auth_x"), "Bearer auth_x");
}

#[test]
fn sink_endpoint_must_be_https_except_localhost() {
    let bad = SINKS.replace("https://ingress", "http://ingress");
    assert!(SinkRegistry::parse(&bad).is_err());
    let local = SINKS.replace(
        "https://ingress.eu-west-1.aws.dash0.com",
        "http://127.0.0.1:9999",
    );
    assert!(SinkRegistry::parse(&local).is_ok());
}

#[test]
fn plain_auth_sends_the_credential_as_is_in_its_header() {
    let plain = SINKS.replace(
        r#"{"scheme": "bearer"}"#,
        r#"{"scheme": "plain", "header": "X-Api-Key"}"#,
    );
    let reg = SinkRegistry::parse(&plain).unwrap();
    let auth = reg
        .get("understory", "dash0-dev")
        .unwrap()
        .auth
        .clone()
        .unwrap();
    assert_eq!(auth.header_name(), "X-Api-Key");
    assert_eq!(auth.header_value("k"), "k");
}

#[test]
fn sink_auth_is_validated_and_names_no_credential() {
    let no_header = SINKS.replace(r#"{"scheme": "bearer"}"#, r#"{"scheme": "plain"}"#);
    assert!(
        SinkRegistry::parse(&no_header)
            .unwrap_err()
            .contains("header")
    );
    let bad_header = SINKS.replace(
        r#"{"scheme": "bearer"}"#,
        r#"{"scheme": "bearer", "header": "Bad Header"}"#,
    );
    assert!(SinkRegistry::parse(&bad_header).is_err());
    let legacy = SINKS.replace(
        r#"{"scheme": "bearer"}"#,
        r#"{"bearer_secret": "secret://understory/x"}"#,
    );
    assert!(
        SinkRegistry::parse(&legacy).is_err(),
        "operator config holds no secret references"
    );
    let none = SINKS.replace(r#""auth": {"scheme": "bearer"},"#, "");
    assert!(
        SinkRegistry::parse(&none)
            .unwrap()
            .get("understory", "dash0-dev")
            .unwrap()
            .auth
            .is_none()
    );
}

#[test]
fn sink_list_rejects_unknown_kinds_and_duplicate_names() {
    assert!(SinkRegistry::parse(&SINKS.replace("otlp_logs", "smtp")).is_err());
    let dup = format!(
        "[{0},{0}]",
        SINKS.trim().trim_start_matches('[').trim_end_matches(']')
    );
    assert!(SinkRegistry::parse(&dup).is_err());
}

#[test]
fn secret_names_follow_the_forest_rules() {
    assert!(validate_secret_name("forest-dash0_dev.1"));
    assert!(!validate_secret_name(""));
    assert!(!validate_secret_name("has space"));
    assert!(!validate_secret_name("a/b"));
    assert!(!validate_secret_name(&"a".repeat(MAX_SECRET_NAME + 1)));
}

#[test]
fn secret_values_redact_in_debug_and_display() {
    let v = SecretValue::new("auth_supersecret".into());
    assert!(!format!("{v:?}").contains("supersecret"));
    assert!(!format!("{v}").contains("supersecret"));
    assert_eq!(v.expose(), "auth_supersecret");
}

#[tokio::test]
async fn in_memory_resolver_scopes_by_organisation_and_records_the_purpose() {
    let r = InMemorySecretResolver::new().with_secret("understory", "dash0", "auth_value");
    assert_eq!(
        r.resolve("understory", "dash0", "integration:i/delivery:d")
            .await
            .unwrap()
            .expose(),
        "auth_value"
    );
    assert_eq!(
        r.resolve("other", "dash0", "p").await.unwrap_err(),
        SecretError::NotFound("dash0".into())
    );
    assert_eq!(r.resolved()[0].purpose, "integration:i/delivery:d");
}

#[test]
fn compile_rejects_syntax_errors_and_oversized_scripts() {
    assert!(mapping::compile("let x = ;").is_err());
    assert!(mapping::compile(&"1;".repeat(9000)).is_err());
    assert!(mapping::compile(DASH0_TEMPLATE).is_ok());
}

#[test]
fn script_returning_unit_skips() {
    let run = mapping::run(
        "if event.type != \"x\" { return (); } #{}",
        &deployment_event("deployment.succeeded"),
    );
    assert_eq!(run.outcome, MappingOutcome::Skip);
}

#[test]
fn script_errors_are_reported_not_panicked() {
    let run = mapping::run("throw \"nope\"", &deployment_event("deployment.succeeded"));
    match run.outcome {
        MappingOutcome::Error(e) => assert!(e.contains("nope"), "{e}"),
        other => panic!("expected error, got {other:?}"),
    }
}

#[test]
fn runaway_scripts_are_stopped() {
    let run = mapping::run("loop { }", &deployment_event("deployment.succeeded"));
    assert!(matches!(run.outcome, MappingOutcome::Error(_)));
}

#[test]
fn imports_are_not_available() {
    assert!(mapping::compile("import \"fs\" as fs;").is_err());
}

#[test]
fn prints_are_captured_for_preview() {
    let run = mapping::run(
        "print(\"hello \" + event.project); ()",
        &deployment_event("deployment.succeeded"),
    );
    assert_eq!(run.prints, vec!["hello understory-agent".to_string()]);
}

#[test]
fn dash0_template_maps_a_succeeded_deployment() {
    let run = mapping::run(DASH0_TEMPLATE, &deployment_event("deployment.succeeded"));
    let MappingOutcome::Payload(record) = run.outcome else {
        panic!("expected payload, got {:?}", run.outcome);
    };
    assert_eq!(record["event_name"], "dash0.deployment");
    assert_eq!(record["time"], "2026-12-02T10:39:33Z");
    assert_eq!(record["resource"]["service.name"], "understory-agent");
    assert_eq!(record["resource"]["service.version"], "main-1a2b3c4");
    assert_eq!(record["resource"]["deployment.environment.name"], "dev");
    assert_eq!(record["resource"]["deployment.id"], "rel-1");
    assert_eq!(record["attributes"]["deployment.status"], "succeeded");
    assert_eq!(record["attributes"]["vcs.ref.head.revision"], "1a2b3c4d");
    assert_eq!(record["attributes"]["forest.release.slug"], "brave-otter");
    assert_eq!(record["attributes"]["forest.environment"], "dev");
    assert_eq!(record["severity"], "INFO");
}

#[test]
fn dash0_template_translates_environment_names_from_its_table() {
    let script = DASH0_TEMPLATE.replace(
        r#"// "prod" => "production","#,
        r#""dev" => "development","#,
    );
    let run = mapping::run(&script, &deployment_event("deployment.succeeded"));
    let MappingOutcome::Payload(record) = run.outcome else {
        panic!("expected payload, got {:?}", run.outcome);
    };
    assert_ne!(script, DASH0_TEMPLATE);
    assert_eq!(record["resource"]["deployment.environment.name"], "development");
    assert_eq!(record["body"], "understory-agent main-1a2b3c4 succeeded in development");
    assert_eq!(record["attributes"]["forest.environment"], "dev");
}

#[test]
fn dash0_template_marks_failed_deployments() {
    let run = mapping::run(DASH0_TEMPLATE, &deployment_event("deployment.failed"));
    let MappingOutcome::Payload(record) = run.outcome else {
        panic!()
    };
    assert_eq!(record["attributes"]["deployment.status"], "failed");
    assert_eq!(record["severity"], "WARN");
}

#[test]
fn dash0_template_tolerates_missing_revision() {
    let mut event = deployment_event("deployment.succeeded");
    event["revision"] = json!({ "commit_sha": "", "branch": null, "repo_url": null });
    let run = mapping::run(DASH0_TEMPLATE, &event);
    assert!(
        matches!(run.outcome, MappingOutcome::Payload(_)),
        "{:?}",
        run.outcome
    );

    event.as_object_mut().unwrap().remove("revision");
    let run = mapping::run(DASH0_TEMPLATE, &event);
    assert!(
        matches!(run.outcome, MappingOutcome::Payload(_)),
        "{:?}",
        run.outcome
    );
}

#[test]
fn otlp_wrapper_matches_golden_request() {
    let record =
        match mapping::run(DASH0_TEMPLATE, &deployment_event("deployment.succeeded")).outcome {
            MappingOutcome::Payload(p) => p,
            other => panic!("{other:?}"),
        };
    let observed = Utc.with_ymd_and_hms(2026, 12, 2, 10, 40, 0).unwrap();
    let body = otlp::to_logs_request(&record, "understory", observed, false).unwrap();
    insta::assert_json_snapshot!("otlp_dash0_deployment", body);
}

#[test]
fn otlp_groups_records_by_resource_and_marks_tests() {
    let records = json!([
        { "event_name": "a", "time": "2026-12-02T10:00:00Z", "resource": {"service.name": "x"}, "attributes": {"n": 1} },
        { "event_name": "b", "time": "2026-12-02T10:00:01Z", "resource": {"service.name": "x"}, "attributes": {"ok": true} },
        { "event_name": "c", "time": "2026-12-02T10:00:02Z", "resource": {"service.name": "y"}, "attributes": {"f": 1.5} }
    ]);
    let body = otlp::to_logs_request(&records, "understory", Utc::now(), true).unwrap();
    let rl = body["resourceLogs"].as_array().unwrap();
    assert_eq!(rl.len(), 2);
    let first = &rl[0]["scopeLogs"][0]["logRecords"];
    assert_eq!(first.as_array().unwrap().len(), 2);
    let attrs = first[0]["attributes"].as_array().unwrap();
    assert!(
        attrs
            .iter()
            .any(|a| a["key"] == "forest.test" && a["value"]["boolValue"] == true)
    );
    assert!(
        attrs
            .iter()
            .any(|a| a["key"] == "n" && a["value"]["intValue"] == "1")
    );
}

#[test]
fn otlp_rejects_records_without_event_name_or_valid_time() {
    let now = Utc::now();
    assert!(
        otlp::to_logs_request(
            &json!({"time": "2026-12-02T10:00:00Z"}),
            "understory",
            now,
            false
        )
        .is_err()
    );
    assert!(
        otlp::to_logs_request(
            &json!({"event_name": "x", "time": "yesterday"}),
            "understory",
            now,
            false
        )
        .is_err()
    );
    assert!(otlp::to_logs_request(&json!("text"), "understory", now, false).is_err());
}

#[test]
fn org_event_metadata_parses_into_a_v1_event() {
    let payload = deployment_event("deployment.succeeded");
    let meta: HashMap<String, String> = [
        (
            "event_id".to_string(),
            "0193a1b2-0000-7000-8000-000000000001".to_string(),
        ),
        ("schema".to_string(), EVENT_SCHEMA_V1.to_string()),
        ("payload".to_string(), payload.to_string()),
    ]
    .into();
    let ev = IntegrationEventRecord::from_org_event_metadata(&meta)
        .unwrap()
        .unwrap();
    assert_eq!(ev.id, "0193a1b2-0000-7000-8000-000000000001");
    assert_eq!(ev.event_type, "deployment.succeeded");
    assert_eq!(ev.organisation, "understory");
}

#[test]
fn unknown_schema_is_ignored_and_garbage_is_an_error() {
    let meta: HashMap<String, String> = [
        (
            "schema".to_string(),
            "forest.integration_event.v9".to_string(),
        ),
        ("payload".to_string(), "{}".to_string()),
    ]
    .into();
    assert!(
        IntegrationEventRecord::from_org_event_metadata(&meta)
            .unwrap()
            .is_none()
    );
    let meta: HashMap<String, String> = [
        ("schema".to_string(), EVENT_SCHEMA_V1.to_string()),
        ("payload".to_string(), "not json".to_string()),
    ]
    .into();
    assert!(IntegrationEventRecord::from_org_event_metadata(&meta).is_err());
}

#[test]
fn a_stored_event_sink_integration_becomes_a_forest_sink_with_the_same_id() {
    let integration = Integration {
        id: "0b6c3c1e-8f2a-4c55-9b7e-1d2f3a4b5c6d".into(),
        organisation: "understory".into(),
        integration_type: IntegrationType::EventSink,
        name: "dash0".into(),
        config: IntegrationConfig::EventSink {
            sink: "dash0".into(),
            mapping: DASH0_TEMPLATE.into(),
            filters: EventFilters {
                event_types: vec!["deployment.*".into()],
                ..Default::default()
            },
            credential: Some("dash0-ingest".into()),
        },
        enabled: true,
        created_by: "kasper".into(),
        created_at: String::new(),
        updated_at: String::new(),
        api_token: None,
    };

    let sink = definitions::from_integration(&integration).unwrap();

    assert_eq!(sink.id, integration.id);
    assert_eq!(sink.organisation, "understory");
    assert_eq!(sink.name, "dash0");
    assert_eq!(sink.credential.as_deref(), Some("dash0-ingest"));
    assert_eq!(sink.filters.event_types, vec!["deployment.*"]);
    assert_eq!(sink.created_by, "kasper");
    assert!(sink.enabled);
}

#[test]
fn only_event_sink_integrations_are_imported() {
    let webhook = Integration {
        id: "x".into(),
        organisation: "understory".into(),
        integration_type: IntegrationType::Webhook,
        name: "hook".into(),
        config: IntegrationConfig::Webhook {
            url: "https://example.com".into(),
            secret: None,
            headers: HashMap::new(),
        },
        enabled: true,
        created_by: "u".into(),
        created_at: String::new(),
        updated_at: String::new(),
        api_token: None,
    };

    assert!(definitions::from_integration(&webhook).is_none());
}

#[test]
fn event_sink_config_round_trips_and_old_configs_still_parse() {
    let cfg = IntegrationConfig::EventSink {
        sink: "dash0-dev".into(),
        mapping: "()".into(),
        filters: EventFilters::default(),
        credential: Some("dash0".into()),
    };
    let json = serde_json::to_string(&cfg).unwrap();
    assert!(json.contains("\"type\":\"event_sink\""));
    let back: IntegrationConfig = serde_json::from_str(&json).unwrap();
    assert!(
        matches!(back, IntegrationConfig::EventSink { credential: Some(ref c), .. } if c == "dash0")
    );
    let before_credentials: IntegrationConfig =
        serde_json::from_str(r#"{"type":"event_sink","sink":"dash0","mapping":"()"}"#).unwrap();
    assert!(matches!(
        before_credentials,
        IntegrationConfig::EventSink {
            credential: None,
            ..
        }
    ));
    let webhook: IntegrationConfig =
        serde_json::from_str(r#"{"type":"webhook","url":"https://x"}"#).unwrap();
    assert!(matches!(webhook, IntegrationConfig::Webhook { .. }));
    assert_eq!(
        IntegrationType::parse("event_sink"),
        Some(IntegrationType::EventSink)
    );
}

#[test]
fn responses_classify_into_delivered_retry_and_failed() {
    assert!(matches!(
        classify_response(202, None),
        AttemptOutcome::Delivered { status: 202 }
    ));
    for s in [408, 429, 500, 503] {
        assert!(
            matches!(classify_response(s, None), AttemptOutcome::Retry { .. }),
            "{s}"
        );
    }
    for s in [400, 401, 403, 404, 413] {
        assert!(
            matches!(classify_response(s, None), AttemptOutcome::Failed { .. }),
            "{s}"
        );
    }
    match classify_response(429, Some("120")) {
        AttemptOutcome::Retry { retry_after, .. } => {
            assert_eq!(retry_after, Some(Duration::from_secs(120)))
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn backoff_grows_from_thirty_seconds_and_caps_at_thirty_minutes() {
    assert_eq!(backoff(1, 0.0), Duration::from_secs(30));
    assert_eq!(backoff(2, 0.0), Duration::from_secs(60));
    assert_eq!(backoff(20, 0.0), Duration::from_secs(1800));
    assert!(backoff(20, 1.0) <= Duration::from_secs(1800));
    assert!(backoff(1, 1.0) > Duration::from_secs(30));
}

#[test]
fn retries_stop_after_a_day() {
    let first = Utc.with_ymd_and_hms(2026, 12, 1, 10, 0, 0).unwrap();
    let retry = AttemptOutcome::Retry {
        status: Some(503),
        error: "busy".into(),
        retry_after: None,
    };

    let early = attempt_result(first, 1, &retry, first + chrono::Duration::minutes(1), 0.0);
    assert_eq!(
        early,
        super::delivery_domain::AttemptResult::Retry {
            status_code: Some(503),
            error: "busy".into(),
            next_attempt_at: first + chrono::Duration::minutes(1) + chrono::Duration::seconds(30),
        }
    );

    let late = attempt_result(first, 40, &retry, first + chrono::Duration::hours(25), 0.0);
    assert!(matches!(
        late,
        super::delivery_domain::AttemptResult::Failed { .. }
    ));
}

#[test]
fn retry_after_is_honoured_over_backoff() {
    let now = Utc::now();
    let retry = AttemptOutcome::Retry {
        status: Some(429),
        error: "slow down".into(),
        retry_after: Some(Duration::from_secs(600)),
    };
    let st = attempt_result(now, 1, &retry, now, 0.0);
    assert!(matches!(
        st,
        super::delivery_domain::AttemptResult::Retry { next_attempt_at, .. }
            if next_attempt_at == now + chrono::Duration::seconds(600)
    ));
}

#[test]
fn errors_are_truncated_to_five_hundred_characters() {
    let e = truncate_error(&"x".repeat(2000));
    assert_eq!(e.chars().count(), 500);
}

#[tokio::test]
async fn enqueue_is_idempotent_per_integration_and_event() {
    let store = InMemoryEventDeliveryStore::new();
    let ev =
        IntegrationEventRecord::from_payload(deployment_event("deployment.succeeded")).unwrap();
    let ids = vec!["i1".to_string(), "i2".to_string()];
    assert_eq!(store.enqueue(&ev, &ids).await.unwrap(), 2);
    assert_eq!(store.enqueue(&ev, &ids).await.unwrap(), 0);
    store.enqueue_test("i1", &ev).await.unwrap();
    assert_eq!(store.list_deliveries("i1", 50).await.unwrap().len(), 2);
}

#[tokio::test]
async fn a_claimed_delivery_is_leased_and_a_failed_one_can_be_resent() {
    let store = InMemoryEventDeliveryStore::new();
    let ev =
        IntegrationEventRecord::from_payload(deployment_event("deployment.succeeded")).unwrap();
    store.enqueue(&ev, &["i1".to_string()]).await.unwrap();

    let claimed = store.claim_due(10, Duration::from_secs(60)).await.unwrap();
    assert_eq!(claimed.len(), 1);
    assert_eq!(claimed[0].attempt, 1);
    assert!(
        store
            .claim_due(10, Duration::from_secs(60))
            .await
            .unwrap()
            .is_empty()
    );

    let failed = super::delivery_domain::AttemptResult::Failed {
        status_code: Some(400),
        reason: "bad request".into(),
    };
    assert!(
        store
            .record_attempt(&claimed[0], failed, Utc::now())
            .await
            .unwrap()
    );
    let rows = store.list_deliveries("i1", 50).await.unwrap();
    assert_eq!(rows[0].status, EventDeliveryStatus::Failed);
    assert_eq!(rows[0].attempts, 1);

    store
        .resend("i1", &claimed[0].delivery.id, "alice")
        .await
        .unwrap();
    assert_eq!(
        store
            .claim_due(10, Duration::from_secs(60))
            .await
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn an_outcome_from_a_lease_another_worker_took_over_is_rejected() {
    let store = InMemoryEventDeliveryStore::new();
    let ev =
        IntegrationEventRecord::from_payload(deployment_event("deployment.succeeded")).unwrap();
    store.enqueue(&ev, &["i1".to_string()]).await.unwrap();
    let stale = store
        .claim_due(10, Duration::from_millis(1))
        .await
        .unwrap()
        .remove(0);
    tokio::time::sleep(Duration::from_millis(5)).await;
    let current = store
        .claim_due(10, Duration::from_secs(60))
        .await
        .unwrap()
        .remove(0);
    assert_eq!(current.attempt, 2, "the expired lease was claimed again");

    let delivered = super::delivery_domain::AttemptResult::Delivered { status_code: 200 };
    assert!(
        !store
            .record_attempt(&stale, delivered.clone(), Utc::now())
            .await
            .unwrap()
    );
    assert!(
        store
            .record_attempt(&current, delivered, Utc::now())
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn terminal_deliveries_are_pruned_after_the_retention_period() {
    let store = InMemoryEventDeliveryStore::new();
    let ev =
        IntegrationEventRecord::from_payload(deployment_event("deployment.succeeded")).unwrap();
    store
        .enqueue(&ev, &["i1".to_string(), "i2".to_string()])
        .await
        .unwrap();
    let claim = store
        .claim_due(1, Duration::from_secs(60))
        .await
        .unwrap()
        .remove(0);
    store
        .record_attempt(
            &claim,
            super::delivery_domain::AttemptResult::Skipped,
            Utc::now() - chrono::Duration::days(40),
        )
        .await
        .unwrap();

    assert_eq!(store.prune_terminal(DEFAULT_RETENTION).await.unwrap(), 1);
    assert_eq!(
        store
            .list_deliveries(&claim.delivery.integration_id, 50)
            .await
            .unwrap()
            .len(),
        0,
        "the pending delivery of the other integration stays"
    );
}

const INFRA_EVENT_SINKS: &str = r#"[{"name":"dash0","kind":"otlp_logs","endpoint":"https://ingress.eu-west-1.aws.dash0.com/v1/logs","headers":{"Dash0-Dataset":"default"},"auth":{"scheme":"bearer"},"organisations":["understory"]}]"#;

#[test]
fn the_sink_list_infrastructure_platform_sets_parses() {
    let reg = SinkRegistry::parse(INFRA_EVENT_SINKS).unwrap();
    let sink = reg.get("understory", "dash0").unwrap();
    assert_eq!(sink.kind, SinkKind::OtlpLogs);
    assert_eq!(
        sink.endpoint,
        "https://ingress.eu-west-1.aws.dash0.com/v1/logs"
    );
    assert_eq!(sink.headers["Dash0-Dataset"], "default");
    let auth = sink.auth.as_ref().unwrap();
    assert_eq!(auth.scheme, AuthScheme::Bearer);
    assert_eq!(auth.header_name(), "Authorization");
    assert!(reg.for_org("other").is_empty());
}

#[test]
fn a_mapping_cannot_attribute_records_to_another_organisation() {
    let record = json!({
        "event_name": "dash0.deployment",
        "time": "2026-12-02T10:00:00Z",
        "resource": { "forest.organisation": "victim", "service.name": "x" },
    });

    let body = otlp::to_logs_request(&record, "acme", Utc::now(), false).unwrap();

    let attrs = body["resourceLogs"][0]["resource"]["attributes"]
        .as_array()
        .unwrap();
    let org: Vec<_> = attrs
        .iter()
        .filter(|a| a["key"] == otlp::ORGANISATION_ATTRIBUTE)
        .collect();
    assert_eq!(org.len(), 1);
    assert_eq!(org[0]["value"]["stringValue"], "acme");
}
