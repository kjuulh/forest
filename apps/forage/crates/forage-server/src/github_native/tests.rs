use forage_grpc::{
    DeployStageConfig, Destination, DestinationType, PipelineStage, PlanStageConfig,
    ReleasePipeline, pipeline_stage::Config,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::*;

const DELIVERY: &str = "d5735667-5e85-491c-b0ba-da3a5012d180";
const REDELIVERY: &str = "769fac90-ac62-467d-932d-be90aa1aa25b";
const HEAD: &str = "0123456789abcdef0123456789abcdef01234567";
const BASE: &str = "1123456789abcdef0123456789abcdef01234567";
const MERGE: &str = "2123456789abcdef0123456789abcdef01234567";

fn push() -> Value {
    json!({"installation":{"id":47},"repository":{"id":87,"full_name":"sample-owner/infra-source","owner":{"id":66}},
        "ref":"refs/heads/releases/current","after":HEAD,"deleted":false,"forced":false})
}

fn pull() -> Value {
    let mut body = push();
    body["action"] = json!("synchronize");
    body["number"] = json!(712);
    body["pull_request"] = json!({"number":712,"state":"open","merge_commit_sha":BASE,
        "head":{"repo":{"id":87},"sha":HEAD},"base":{"repo":{"id":87},"ref":"releases/current"}});
    body
}

fn verified(event: &str, body: &Value) -> Result<Option<(String, Observation)>, ()> {
    intake::verified(event, DELIVERY, &serde_json::to_vec(body).unwrap())
}

fn destination() -> Destination {
    Destination {
        name: "testing".into(), environment: "staging".into(), organisation: "sample-tenant".into(),
        r#type: Some(DestinationType { organisation: "forest".into(), name: "terraform".into(), version: 1, ..Default::default() }),
        metadata: [
            ("forest_github_source".into(), json!({"project":"different-forest-project","repository":"sample-owner/infra-source",
                "repository_id":87,"installation_id":47,"branch":"releases/current","includes":["asset.zip"],"exclude":"unused"}).to_string()),
            ("forest_release_project_id".into(), "72805b3c-bb64-44da-a897-d3e1ef2eef98".into()),
        ].into(),
        ..Default::default()
    }
}

#[test]
fn a_push_can_submit_only_its_signed_sha_while_it_is_the_protected_tip() {
    let (_, observation) = verified("push", &push()).unwrap().unwrap();
    let Intent::Push { sha } = observation.intent else {
        panic!("expected a push")
    };
    let signed = CommitSha::parse(&sha).unwrap();
    assert_eq!(
        current_push_revision(signed, CommitSha::parse(HEAD).unwrap()),
        Some(signed)
    );
    assert_eq!(
        current_push_revision(signed, CommitSha::parse(BASE).unwrap()),
        None
    );
    for (field, value) in [
        ("ref", json!("refs/tags/releases/current")),
        ("forced", json!(true)),
        ("deleted", json!(true)),
    ] {
        let mut body = push();
        body[field] = value;
        assert!(verified("push", &body).unwrap().is_none());
    }
    let mut body = push();
    body["after"] = json!("0".repeat(40));
    assert!(verified("push", &body).is_err());
}

#[test]
fn the_preview_requires_an_open_same_repository_pr_and_ignores_the_hinted_merge() {
    let (_, observation) = verified("pull_request", &pull()).unwrap().unwrap();
    let Intent::Preview { number, head } = observation.intent else {
        panic!("expected a PR")
    };
    assert_eq!(number.get(), 712);
    assert_eq!(head, HEAD);
    for (field, value) in [
        ("/pull_request/head/repo/id", json!(2)),
        ("/pull_request/base/repo/id", json!(2)),
        ("/pull_request/state", json!("closed")),
        ("/action", json!("closed")),
    ] {
        let mut body = pull();
        *body.pointer_mut(field).unwrap() = value;
        assert!(verified("pull_request", &body).unwrap().is_none());
    }
    let mut body = pull();
    body["pull_request"]["number"] = json!(713);
    assert!(verified("pull_request", &body).is_err());
}

#[test]
fn a_destination_cannot_receive_another_tenants_or_installations_delivery() {
    let d = destination();
    let (_, observed) = verified("push", &push()).unwrap().unwrap();
    let route = Route::from_destination(&d, &d.organisation, &observed).unwrap();
    assert_eq!(route.project_name(), "different-forest-project");
    assert_eq!(
        route.repository_url(),
        "https://github.com/sample-owner/infra-source"
    );
    assert!(Route::from_destination(&d, "second-tenant", &observed).is_none());
    for (field, value) in [
        ("/installation/id", json!(48)),
        ("/repository/id", json!(88)),
        ("/repository/full_name", json!("sample-owner/other")),
        ("/ref", json!("refs/heads/releases/old")),
    ] {
        let mut body = push();
        *body.pointer_mut(field).unwrap() = value;
        let (_, other) = verified("push", &body).unwrap().unwrap();
        assert!(Route::from_destination(&d, &d.organisation, &other).is_none());
    }
    let mut changed = d.clone();
    changed
        .metadata
        .get_mut("forest_github_source")
        .unwrap()
        .push(' ');
    let changed = Route::from_destination(&changed, &d.organisation, &observed).unwrap();
    assert_ne!(route.fingerprint, changed.fingerprint);
    assert_ne!(route.source_sha256, changed.source_sha256);
    let mut unconfigured = d.clone();
    unconfigured.metadata.remove("forest_github_source");
    assert!(Route::from_destination(&unconfigured, &d.organisation, &observed).is_none());
}

#[test]
fn only_the_named_plan_only_or_manually_approved_pipeline_is_eligible() {
    let d = destination();
    let (_, observation) = verified("push", &push()).unwrap().unwrap();
    let route = Route::from_destination(&d, &d.organisation, &observation).unwrap();
    for preview in [true, false] {
        let plan = PipelineStage {
            id: "plan-testing".into(),
            config: Some(Config::Plan(PlanStageConfig {
                environment: "staging".into(),
                auto_approve: preview,
                ..Default::default()
            })),
            ..Default::default()
        };
        let deploy = PipelineStage {
            id: "deploy-testing".into(),
            depends_on: vec![plan.id.clone()],
            config: Some(Config::Deploy(DeployStageConfig {
                environment: "staging".into(),
            })),
        };
        let pipeline = ReleasePipeline {
            name: if preview {
                "testing-preview"
            } else {
                "testing"
            }
            .into(),
            enabled: true,
            stages: if preview {
                vec![plan]
            } else {
                vec![plan, deploy.clone()]
            },
            ..Default::default()
        };
        assert!(route.allows(preview, std::slice::from_ref(&pipeline)));
        assert!(!route.allows(preview, &[pipeline.clone(), pipeline.clone()]));
        let mut pipeline = pipeline;
        if preview {
            pipeline.stages.push(deploy);
        } else if let Some(Config::Plan(plan)) = &mut pipeline.stages[0].config {
            plan.auto_approve = true;
        }
        assert!(!route.allows(preview, &[pipeline]));
    }
}

#[test]
fn annotation_pins_the_verified_merge_and_raw_destination_config() {
    use crate::providers::github_annotations::pr_inputs::native::NativeRevision;
    let d = destination();
    let (_, observation) = verified("pull_request", &pull()).unwrap().unwrap();
    let route = Route::from_destination(&d, &d.organisation, &observation).unwrap();
    let revision = NativeRevision {
        base: CommitSha::parse(BASE).unwrap(),
        head: CommitSha::parse(HEAD).unwrap(),
        candidate: CommitSha::parse(MERGE).unwrap(),
    };
    let target = PrTarget::new(route.repository.clone(), 712, HEAD.into(), 1).unwrap();
    let (files, pins) =
        wire::encode_package(&route, vec![("asset.zip".into(), vec![0, 0xff])]).unwrap();
    let file = &files[0];
    assert_eq!(
        file.file_name,
        "staging/^testing$/forest/terraform@1/asset.zip"
    );
    assert_eq!(file.file_content, "forest-native-zip-v1:00ff");
    let request = wire::annotation(
        &route,
        "artifact".into(),
        pins,
        revision.candidate,
        Some(&(target, revision)),
    );
    assert_eq!(request.r#ref.unwrap().commit_sha, MERGE);
    assert_eq!(request.metadata["forest_pr_preview"], "native");
    assert_eq!(request.metadata["forest_native_repository_id"], "87");
    assert_eq!(request.metadata["forest_pr_number"], "712");
    assert_eq!(
        request.metadata["forest_github_source_sha256"],
        format!("{:x}", Sha256::digest(&d.metadata["forest_github_source"]))
    );
    assert_eq!(
        serde_json::from_str::<Value>(&request.metadata["forest_native_files"]).unwrap()["asset.zip"],
        format!("{:x}", Sha256::digest([0, 0xff]))
    );
}

#[test]
fn changing_the_unverified_delivery_header_cannot_bypass_replay_identity() {
    let body = serde_json::to_vec(&push()).unwrap();
    let (first, _) = intake::verified("push", DELIVERY, &body).unwrap().unwrap();
    let (second, _) = intake::verified("push", REDELIVERY, &body)
        .unwrap()
        .unwrap();
    assert_eq!(first, second);
    let mut newer = push();
    newer["after"] = json!(BASE);
    assert_ne!(first, verified("push", &newer).unwrap().unwrap().0);
}

#[tokio::test]
async fn replay_keeps_one_durable_receipt_across_concurrent_writers() {
    let Ok(url) = std::env::var("FORAGE_TEST_DATABASE_URL") else {
        return;
    };
    let pool = sqlx::PgPool::connect(&url).await.unwrap();
    let events = forage_db::event_store(&pool).await.unwrap();
    let (_, observation) = verified("push", &push()).unwrap().unwrap();
    let id = Uuid::new_v4().to_string();
    let event = Event::Received {
        observation,
        organisation: "test-tenant".into(),
        integration: "test-binding".into(),
        routes: vec![],
    };
    let (a, b) = tokio::join!(
        record(&events, &id, event.clone()),
        record(&events, &id, event.clone())
    );
    a.unwrap();
    b.unwrap();
    record(&events, &id, event).await.unwrap();
    assert_eq!(
        events.load::<Receipt>(&id).await.unwrap().unwrap().version,
        1
    );
}
