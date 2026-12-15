use forest_grpc_interface::{CreateOrganisationRequest, GetPlanOutputRequest, RegisterRequest};
use forest_server::PolicyScriptFeaturesState;
use forest_server::domains::policy_decision::{PolicyDecision, PolicyOutcome};
use forest_server::intent_coordinator;
use forest_server::services::policy_decisions::PolicyDecisionsState;
use forest_server::services::release_policy::ReleasePolicies;
use uuid::Uuid;

use crate::accepttest::fixtures::{Fixture, fixture};

const ROUTES_PAST_STAGING: &str = r#"
if release.plan == () { require_human("no plan") }
else if release.stage.kind != "stage" { deny("not a policy stage") }
else { route("skip-staging", "only images move") }
"#;
const DENIES: &str = r#"deny("not today")"#;
const APPROVES: &str = r#"approve("fine")"#;

fn authed<T>(token: &str, inner: T) -> tonic::Request<T> {
    let mut req = tonic::Request::new(inner);
    let val: tonic::metadata::MetadataValue<_> =
        format!("Bearer {token}").parse().expect("valid metadata");
    req.metadata_mut().insert("authorization", val);
    req
}

struct Scene {
    f: Fixture,
    org: String,
    token: String,
    project_id: Uuid,
    destination_id: Uuid,
}

impl Scene {
    async fn new() -> anyhow::Result<Self> {
        let f = fixture().await?;
        let suffix = Uuid::now_v7();
        let org = format!("policy-stage-org-{suffix}");
        let environment = format!("policy-stage-env-{suffix}");
        let registered = f
            .users()
            .register(RegisterRequest {
                username: format!("policy-stage-{suffix}"),
                email: format!("{suffix}@test.com"),
                password: "TestPassword123!".into(),
            })
            .await?
            .into_inner();
        let token = registered.tokens.expect("tokens").access_token;
        f.organisations()
            .create_organisation(authed(
                &token,
                CreateOrganisationRequest { name: org.clone() },
            ))
            .await?;
        let environment_id: Uuid = sqlx::query_scalar(
            "INSERT INTO environments (organisation, name) VALUES ($1, $2) RETURNING id",
        )
        .bind(&org)
        .bind(&environment)
        .fetch_one(&f.db)
        .await?;
        let destination_id: Uuid = sqlx::query_scalar(
            r#"INSERT INTO destinations
                   (name, environment, organisation, type_organisation, type_name,
                    type_version, metadata, environment_id)
               VALUES ($1, $2, $3, 'forest', 'terraform', 1, '{}', $4)
               RETURNING id"#,
        )
        .bind(format!("dev-{suffix}"))
        .bind(&environment)
        .bind(&org)
        .bind(environment_id)
        .fetch_one(&f.db)
        .await?;
        let project_id: Uuid = sqlx::query_scalar(
            "INSERT INTO projects (organisation, project) VALUES ($1, 'routed') RETURNING id",
        )
        .bind(&org)
        .fetch_one(&f.db)
        .await?;
        Ok(Self {
            f,
            org,
            token,
            project_id,
            destination_id,
        })
    }

    /// The policy is seeded through the handler a publish goes through, so the stream and the
    /// `published_by` label are what the API writes.
    async fn policy(&self, name: &str, script: &str) {
        self.f
            .state
            .policy_script_features()
            .publish
            .handle(&self.org, name, script, "test")
            .await
            .expect("publish policy");
    }

    /// `plan-dev` (already planned and approved) → `decide` → one zero-length
    /// wait stage per route. Without `plan-dev`, `decide` comes first.
    async fn routed_intent(&self, policy: &str, with_plan_stage: bool) -> Uuid {
        self.routed_intent_with(policy, with_plan_stage, true).await
    }

    async fn routed_intent_with(
        &self,
        policy: &str,
        with_plan_stage: bool,
        record_plan: bool,
    ) -> Uuid {
        let intent = Uuid::now_v7();
        let mut stages = serde_json::json!({
            "decide": {
                "type": "policy",
                "policies": [policy],
                "depends_on": if with_plan_stage { vec!["plan-dev"] } else { vec![] },
                "routes": {"via-staging": ["wait-staging"], "skip-staging": ["wait-prod"]},
                "default_route": "via-staging"
            },
            "wait-staging": {"type": "wait", "duration_seconds": 0, "depends_on": ["decide"]},
            "wait-prod": {"type": "wait", "duration_seconds": 0, "depends_on": ["decide"]}
        });
        let mut states = serde_json::json!({
            "decide": {"status": "PENDING"},
            "wait-staging": {"status": "PENDING"},
            "wait-prod": {"status": "PENDING"}
        });
        if with_plan_stage {
            stages["plan-dev"] = serde_json::json!({
                "type": "plan", "environment": "dev", "auto_approve": true, "depends_on": []
            });
            states["plan-dev"] = serde_json::json!({
                "status": "SUCCEEDED",
                "approval_status": "APPROVED",
                "completed_at": chrono::Utc::now().to_rfc3339()
            });
        }
        sqlx::query(
            r#"INSERT INTO release_intents
                   (id, artifact, annotation_id, project_id, status, stages, stage_states)
               VALUES ($1, $2, $3, $4, 'ACTIVE', $5, $6)"#,
        )
        .bind(intent)
        .bind(Uuid::now_v7())
        .bind(Uuid::now_v7())
        .bind(self.project_id)
        .bind(stages)
        .bind(states)
        .execute(&self.f.db)
        .await
        .expect("insert intent");

        if with_plan_stage {
            let release = Uuid::now_v7();
            sqlx::query(
                r#"INSERT INTO release_states
                       (release_id, release_intent_id, project_id, destination_id,
                        artifact_id, status, stage_id, mode)
                   VALUES ($1, $2, $3, $4, $5, 'SUCCEEDED', 'plan-dev', 'plan')"#,
            )
            .bind(release)
            .bind(intent)
            .bind(self.project_id)
            .bind(self.destination_id)
            .bind(Uuid::now_v7())
            .execute(&self.f.db)
            .await
            .expect("insert plan release");
            if !record_plan {
                return intent;
            }
            ReleasePolicies::new(self.f.state.event_store.clone())
                .record_plan(release, forest_policy::Plan::default(), 1, "applied".into())
                .await
                .expect("record reduced plan");
        }
        intent
    }

    async fn states(&self, intent: Uuid) -> (String, serde_json::Value) {
        let (status, states): (String, Option<serde_json::Value>) =
            sqlx::query_as("SELECT status, stage_states FROM release_intents WHERE id = $1")
                .bind(intent)
                .fetch_one(&self.f.db)
                .await
                .expect("stage states");
        (status, states.expect("stage states"))
    }

    async fn decision(&self, intent: Uuid) -> PolicyDecision {
        self.f
            .state
            .policy_decisions()
            .decision(intent, "decide")
            .await
            .expect("load decision")
    }

    /// Enough passes for the policy stage and the wait stages after it.
    async fn run_to_completion(&self, intent: Uuid) -> String {
        for _ in 0..6 {
            intent_coordinator::evaluate(&self.f.state, intent)
                .await
                .expect("evaluate");
            let (status, _) = self.states(intent).await;
            if status != "ACTIVE" {
                return status;
            }
        }
        self.states(intent).await.0
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_shadow_policy_stage_records_its_route_once_and_every_stage_after_it_runs()
-> anyhow::Result<()> {
    let s = Scene::new().await?;
    s.policy("route-by-change", ROUTES_PAST_STAGING).await;
    let intent = s.routed_intent("route-by-change", true).await;

    let status = s.run_to_completion(intent).await;

    assert_eq!(status, "SUCCEEDED");
    let (_, states) = s.states(intent).await;
    for stage in ["decide", "wait-staging", "wait-prod"] {
        assert_eq!(states[stage]["status"], "SUCCEEDED", "{stage}: {states}");
    }
    let decision = s.decision(intent).await;
    let decided = decision.decided.clone().expect("decided");
    assert_eq!(
        decided.outcome,
        PolicyOutcome::Route,
        "the policy saw the plan-dev plan at a policy stage: {}",
        decided.reason
    );
    assert_eq!(decided.stage_route.as_deref(), Some("skip-staging"));
    assert!(!decided.enforced);
    assert_eq!(decision.evaluations.len(), 1);
    assert!(decision.evaluations[0].release_id.is_some());

    s.policy("route-by-change", DENIES).await;
    for _ in 0..3 {
        intent_coordinator::evaluate(&s.f.state, intent).await?;
    }
    let again = s.decision(intent).await;
    assert_eq!(again.evaluations, decision.evaluations);
    assert_eq!(again.decided, decision.decided);

    let view =
        s.f.releases()
            .get_plan_output(authed(
                &s.token,
                GetPlanOutputRequest {
                    release_intent_id: intent.to_string(),
                    stage_id: "decide".into(),
                },
            ))
            .await?
            .into_inner();
    let shown = view.policy_decision.expect("the decision is served");
    assert_eq!(shown.stage_route.as_deref(), Some("skip-staging"));
    assert!(view.outputs.is_empty());
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_shadow_deny_does_not_stop_the_pipeline() -> anyhow::Result<()> {
    let s = Scene::new().await?;
    s.policy("no", DENIES).await;
    let intent = s.routed_intent("no", false).await;

    let status = s.run_to_completion(intent).await;

    assert_eq!(status, "SUCCEEDED");
    let (_, states) = s.states(intent).await;
    for stage in ["decide", "wait-staging", "wait-prod"] {
        assert_eq!(states[stage]["status"], "SUCCEEDED", "{stage}: {states}");
    }
    let decision = s.decision(intent).await;
    let decided = decision.decided.expect("decided");
    assert_eq!(decided.outcome, PolicyOutcome::Deny);
    assert_eq!(decided.reason, "not today");
    assert_eq!(decided.stage_route, None, "a deny takes no route");
    assert_eq!(
        decision.evaluations[0].release_id, None,
        "no plan stage comes before this policy stage"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_shadow_approve_would_take_the_default_route() -> anyhow::Result<()> {
    let s = Scene::new().await?;
    s.policy("fine", APPROVES).await;
    let intent = s.routed_intent("fine", true).await;

    assert_eq!(s.run_to_completion(intent).await, "SUCCEEDED");

    let decided = s.decision(intent).await.decided.expect("decided");
    assert_eq!(decided.outcome, PolicyOutcome::Approve);
    assert_eq!(decided.stage_route.as_deref(), Some("via-staging"));
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_plan_stage_whose_plan_is_unavailable_is_a_fault_not_no_plan() -> anyhow::Result<()> {
    let s = Scene::new().await?;
    s.policy("fine", APPROVES).await;
    let intent = s.routed_intent_with("fine", true, false).await;

    assert_eq!(s.run_to_completion(intent).await, "SUCCEEDED");

    let decision = s.decision(intent).await;
    let decided = decision.decided.expect("decided");
    assert_eq!(decided.outcome, PolicyOutcome::RequireHuman);
    assert!(
        decided
            .reason
            .contains("plan stage 'plan-dev' has no readable plan"),
        "{}",
        decided.reason
    );
    assert_eq!(decided.stage_route, None);
    Ok(())
}
