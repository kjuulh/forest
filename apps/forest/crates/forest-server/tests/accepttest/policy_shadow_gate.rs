use forest_grpc_interface::{CreateOrganisationRequest, GetPlanOutputRequest, RegisterRequest};
use forest_server::PolicyScriptFeaturesState;
use forest_server::destinations::terraform_plans::SavedPlan;
use forest_server::destinations::terraformv1::saved_plans_digest;
use forest_server::domains::policy_decision::{PolicyDecision, PolicyOutcome};
use forest_server::intent_coordinator;
use forest_server::services::policy_decisions::PolicyDecisionsState;
use forest_server::services::policy_decisions::{PolicyDecisions, Site, StageToDecide};
use forest_server::services::release_policy::ReleasePolicies;
use uuid::Uuid;

use crate::accepttest::fixtures::{Fixture, fixture};

const APPROVES_WHAT_IT_SEES: &str =
    r#"if release.plan == () { require_human("no plan") } else { approve("the plan was seen") }"#;
const NEVER_APPROVES: &str = r#"require_human("always a person")"#;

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
        let org = format!("shadow-gate-org-{suffix}");
        let environment = format!("shadow-gate-env-{suffix}");
        let registered = f
            .users()
            .register(RegisterRequest {
                username: format!("shadow-gate-{suffix}"),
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
        .bind(format!("prod-{suffix}"))
        .bind(&environment)
        .bind(&org)
        .bind(environment_id)
        .fetch_one(&f.db)
        .await?;
        let project_id: Uuid = sqlx::query_scalar(
            "INSERT INTO projects (organisation, project) VALUES ($1, 'shadow') RETURNING id",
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

    async fn planned_intent(&self, auto_approve: bool, policies: &[&str]) -> Uuid {
        self.planned_intent_in(
            auto_approve,
            policies,
            serde_json::json!({ "status": "ACTIVE" }),
        )
        .await
    }

    async fn planned_intent_in(
        &self,
        auto_approve: bool,
        policies: &[&str],
        stage_state: serde_json::Value,
    ) -> Uuid {
        let intent = Uuid::now_v7();
        sqlx::query(
            r#"INSERT INTO release_intents
                   (id, artifact, annotation_id, project_id, status, stages, stage_states)
               VALUES ($1, $2, $3, $4, 'ACTIVE', $5, $6)"#,
        )
        .bind(intent)
        .bind(Uuid::now_v7())
        .bind(Uuid::now_v7())
        .bind(self.project_id)
        .bind(serde_json::json!({
            "plan-prod": {
                "type": "plan",
                "environment": "prod",
                "auto_approve": auto_approve,
                "approval_policies": policies,
                "depends_on": []
            }
        }))
        .bind(serde_json::json!({ "plan-prod": stage_state }))
        .execute(&self.f.db)
        .await
        .expect("insert intent");

        let release = Uuid::now_v7();
        sqlx::query(
            r#"INSERT INTO release_states
                   (release_id, release_intent_id, project_id, destination_id,
                    artifact_id, status, stage_id, mode)
               VALUES ($1, $2, $3, $4, $5, 'SUCCEEDED', 'plan-prod', 'plan')"#,
        )
        .bind(release)
        .bind(intent)
        .bind(self.project_id)
        .bind(self.destination_id)
        .bind(Uuid::now_v7())
        .execute(&self.f.db)
        .await
        .expect("insert plan release");

        sqlx::query(
            r#"INSERT INTO terraform_plans
                   (release_intent_id, destination_id, work_dir, plan, has_changes)
               VALUES ($1, $2, '.', '\x00', true)"#,
        )
        .bind(intent)
        .bind(self.destination_id)
        .execute(&self.f.db)
        .await
        .expect("insert saved plan");
        let digest = saved_plans_digest(&[SavedPlan {
            work_dir: ".".into(),
            plan: vec![0],
            lock_file: None,
            has_changes: true,
        }]);
        ReleasePolicies::new(self.f.state.event_store.clone())
            .record_plan(release, forest_policy::Plan::default(), 1, digest)
            .await
            .expect("record reduced plan");
        intent
    }

    async fn stage(&self, intent: Uuid) -> serde_json::Value {
        let states: Option<serde_json::Value> =
            sqlx::query_scalar("SELECT stage_states FROM release_intents WHERE id = $1")
                .bind(intent)
                .fetch_one(&self.f.db)
                .await
                .expect("stage states");
        states.expect("stage states")["plan-prod"].clone()
    }

    async fn decision(&self, intent: Uuid) -> PolicyDecision {
        self.f
            .state
            .policy_decisions()
            .decision(intent, "plan-prod")
            .await
            .expect("load decision")
    }

    async fn evaluate(&self, intent: Uuid) {
        intent_coordinator::evaluate(&self.f.state, intent)
            .await
            .expect("evaluate");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_shadow_approve_leaves_the_plan_waiting_for_a_person() -> anyhow::Result<()> {
    let s = Scene::new().await?;
    s.policy("sees-the-plan", APPROVES_WHAT_IT_SEES).await;
    let intent = s.planned_intent(false, &["sees-the-plan"]).await;

    s.evaluate(intent).await;

    let stage = s.stage(intent).await;
    assert_eq!(stage["status"], "ACTIVE");
    assert_eq!(stage["approval_status"], "AWAITING_APPROVAL");
    let decision = s.decision(intent).await;
    let decided = decision.decided.expect("a decision is recorded");
    assert_eq!(
        decided.outcome,
        PolicyOutcome::Approve,
        "the policy saw the saved plan: {}",
        decided.reason
    );
    assert!(!decided.enforced);
    assert_eq!(decision.evaluations.len(), 1);
    assert_eq!(decision.evaluations[0].version, Some(1));
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_shadow_require_human_does_not_stop_an_auto_approved_plan() -> anyhow::Result<()> {
    let s = Scene::new().await?;
    s.policy("never", NEVER_APPROVES).await;
    let intent = s.planned_intent(true, &["never"]).await;

    s.evaluate(intent).await;

    let stage = s.stage(intent).await;
    assert_eq!(stage["status"], "SUCCEEDED");
    assert_eq!(stage["approval_status"], "APPROVED");
    let decided = s.decision(intent).await.decided.expect("decided");
    assert_eq!(decided.outcome, PolicyOutcome::RequireHuman);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_parked_stage_is_evaluated_once_however_often_the_coordinator_runs() -> anyhow::Result<()>
{
    let s = Scene::new().await?;
    s.policy("sees-the-plan", APPROVES_WHAT_IT_SEES).await;
    let intent = s.planned_intent(false, &["sees-the-plan"]).await;

    s.evaluate(intent).await;
    let first = s.decision(intent).await;
    s.policy("sees-the-plan", NEVER_APPROVES).await;
    for _ in 0..3 {
        s.evaluate(intent).await;
    }
    let after = s.decision(intent).await;

    assert_eq!(after.evaluations, first.evaluations);
    assert_eq!(after.decided, first.decided);
    assert_eq!(
        s.stage(intent).await["approval_status"],
        "AWAITING_APPROVAL"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_policy_that_does_not_exist_requires_a_person() -> anyhow::Result<()> {
    let s = Scene::new().await?;
    let intent = s.planned_intent(false, &["not-published"]).await;

    s.evaluate(intent).await;

    let decision = s.decision(intent).await;
    let decided = decision.decided.expect("decided");
    assert_eq!(decided.outcome, PolicyOutcome::RequireHuman);
    assert!(
        decided.reason.contains("does not exist"),
        "{}",
        decided.reason
    );
    assert_eq!(decision.evaluations[0].version, None);
    assert_eq!(
        s.stage(intent).await["approval_status"],
        "AWAITING_APPROVAL"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_plan_stage_without_policies_records_no_decision() -> anyhow::Result<()> {
    let s = Scene::new().await?;
    let intent = s.planned_intent(false, &[]).await;

    s.evaluate(intent).await;

    assert!(s.decision(intent).await.decided.is_none());
    assert_eq!(
        s.stage(intent).await["approval_status"],
        "AWAITING_APPROVAL"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn an_infrastructure_failure_records_nothing_and_a_later_pass_decides() -> anyhow::Result<()>
{
    let s = Scene::new().await?;
    s.policy("sees-the-plan", APPROVES_WHAT_IT_SEES).await;
    let intent = s.planned_intent(false, &["sees-the-plan"]).await;
    let unreachable = sqlx::postgres::PgPoolOptions::new()
        .acquire_timeout(std::time::Duration::from_millis(300))
        .connect_lazy("postgres://nobody:nothing@127.0.0.1:9/none")?;
    let stage = StageToDecide {
        intent_id: intent,
        stage_id: "plan-prod".into(),
        policies: vec!["sees-the-plan".into()],
        site: Site::Approval {
            environment: "prod".into(),
            destroy: false,
        },
    };

    let failed = PolicyDecisions::new(unreachable, s.f.state.event_store.clone())
        .decide_once(&stage)
        .await;

    assert!(
        failed.is_err(),
        "an unreachable database is an error, not a decision"
    );
    assert!(s.decision(intent).await.decided.is_none());
    assert!(s.decision(intent).await.evaluations.is_empty());

    s.evaluate(intent).await;
    let decided = s.decision(intent).await.decided.expect("decided later");
    assert_eq!(decided.outcome, PolicyOutcome::Approve);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn an_approved_stage_still_without_a_decision_gets_one() -> anyhow::Result<()> {
    let s = Scene::new().await?;
    s.policy("sees-the-plan", APPROVES_WHAT_IT_SEES).await;
    let intent = s
        .planned_intent_in(
            true,
            &["sees-the-plan"],
            serde_json::json!({ "status": "SUCCEEDED", "approval_status": "APPROVED" }),
        )
        .await;

    s.evaluate(intent).await;

    assert_eq!(s.stage(intent).await["status"], "SUCCEEDED");
    let decided = s.decision(intent).await.decided.expect("decided");
    assert_eq!(decided.outcome, PolicyOutcome::Approve);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stale_plan_is_not_decided() -> anyhow::Result<()> {
    let s = Scene::new().await?;
    s.policy("sees-the-plan", APPROVES_WHAT_IT_SEES).await;
    let intent = s
        .planned_intent_in(
            false,
            &["sees-the-plan"],
            serde_json::json!({
                "status": "ACTIVE",
                "approval_status": "AWAITING_APPROVAL",
                "stale_by": Uuid::now_v7().to_string()
            }),
        )
        .await;

    s.evaluate(intent).await;

    assert!(s.decision(intent).await.decided.is_none());
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn the_plan_view_survives_an_unreadable_decision() -> anyhow::Result<()> {
    let s = Scene::new().await?;
    let intent = s.planned_intent(false, &["sees-the-plan"]).await;
    let stream = format!("forest-policy-decision-{intent}/plan-prod");
    sqlx::query(
        "INSERT INTO es_streams (stream_id, stream_category, stream_version)
         VALUES ($1, 'forest-policy-decision', 1)",
    )
    .bind(&stream)
    .execute(&s.f.db)
    .await?;
    sqlx::query(
        r#"INSERT INTO es_events (stream_id, stream_version, event_type, data, stream_category)
           VALUES ($1, 1, 'forest-policy-decision.policy_decided',
                   '{"type": "policy_decided"}', 'forest-policy-decision')"#,
    )
    .bind(&stream)
    .execute(&s.f.db)
    .await?;
    assert!(
        s.f.state
            .policy_decisions()
            .decision(intent, "plan-prod")
            .await
            .is_err(),
        "the stream must be unreadable for this test to mean anything"
    );

    let plan =
        s.f.releases()
            .get_plan_output(authed(
                &s.token,
                GetPlanOutputRequest {
                    release_intent_id: intent.to_string(),
                    stage_id: "plan-prod".into(),
                },
            ))
            .await?
            .into_inner();

    assert!(plan.policy_decision.is_none());
    assert_eq!(plan.outputs.len(), 1);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stage_whose_saved_plans_are_gone_is_not_decided() -> anyhow::Result<()> {
    let s = Scene::new().await?;
    s.policy("sees-the-plan", APPROVES_WHAT_IT_SEES).await;
    let intent = s
        .planned_intent_in(
            true,
            &["sees-the-plan"],
            serde_json::json!({ "status": "SUCCEEDED", "approval_status": "APPROVED" }),
        )
        .await;
    sqlx::query("DELETE FROM terraform_plans WHERE release_intent_id = $1")
        .bind(intent)
        .execute(&s.f.db)
        .await?;

    s.evaluate(intent).await;

    let decision = s.decision(intent).await;
    assert!(
        decision.decided.is_none(),
        "a plan already applied or pruned cannot be judged fairly"
    );
    assert!(decision.evaluations.is_empty());
    Ok(())
}
