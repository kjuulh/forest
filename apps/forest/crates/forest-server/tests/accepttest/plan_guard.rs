use forest_server::services::approvals;
use forest_server::services::plan_guard;
use forest_server::services::policy::PolicyRegistryState;
use forest_server::services::release_event_store::ReleaseEventStoreState;
use forest_server::services::supersede::{self, Verdict};
use uuid::Uuid;

use crate::accepttest::fixtures::{Fixture, fixture, isolated_fixture};

fn authed<T>(token: &str, inner: T) -> tonic::Request<T> {
    let mut req = tonic::Request::new(inner);
    req.metadata_mut().insert(
        "authorization",
        format!("Bearer {token}").parse().expect("metadata"),
    );
    req
}

struct Scene {
    f: Fixture,
    project_id: Uuid,
    destination_id: Uuid,
    environment: String,
}

fn pipeline() -> serde_json::Value {
    serde_json::json!({
        "deploy-dev": { "type": "deploy", "environment": "dev", "depends_on": [] },
        "plan-prod": { "type": "plan", "environment": "prod", "depends_on": [] },
        "deploy-prod": {
            "type": "deploy",
            "environment": "prod",
            "depends_on": ["plan-prod", "deploy-dev"]
        }
    })
}

fn stage_states(plan_prod: serde_json::Value, deploy_prod: &str) -> serde_json::Value {
    serde_json::json!({
        "deploy-dev": { "status": "ACTIVE" },
        "plan-prod": plan_prod,
        "deploy-prod": { "status": deploy_prod }
    })
}

fn approved() -> serde_json::Value {
    serde_json::json!({ "status": "SUCCEEDED", "approval_status": "APPROVED" })
}

fn planning() -> serde_json::Value {
    serde_json::json!({ "status": "ACTIVE" })
}

impl Scene {
    async fn new() -> anyhow::Result<Self> {
        Self::with_type("forest", "terraform").await
    }

    async fn with_type(type_organisation: &str, type_name: &str) -> anyhow::Result<Self> {
        Self::in_fixture(fixture().await?, type_organisation, type_name).await
    }

    async fn in_fixture(
        f: Fixture,
        type_organisation: &str,
        type_name: &str,
    ) -> anyhow::Result<Self> {
        let suffix = Uuid::now_v7();
        let org = format!("plan-guard-org-{suffix}");
        let environment = format!("plan-guard-env-{suffix}");

        sqlx::query!(
            "INSERT INTO organisations (id, name) VALUES ($1, $2)",
            Uuid::now_v7(),
            org,
        )
        .execute(&f.db)
        .await?;
        let environment_id = sqlx::query_scalar!(
            "INSERT INTO environments (organisation, name) VALUES ($1, $2) RETURNING id",
            org,
            environment,
        )
        .fetch_one(&f.db)
        .await?;
        let destination_id = sqlx::query_scalar!(
            r#"INSERT INTO destinations
                   (name, environment, organisation, type_organisation, type_name,
                    type_version, metadata, environment_id)
               VALUES ($1, $2, $3, $4, $5, 1, '{}', $6)
               RETURNING id"#,
            format!("prod-{suffix}"),
            environment,
            org,
            type_organisation,
            type_name,
            environment_id,
        )
        .fetch_one(&f.db)
        .await?;
        let project_id = sqlx::query_scalar!(
            "INSERT INTO projects (organisation, project) VALUES ($1, 'agent-gateway') RETURNING id",
            org,
        )
        .fetch_one(&f.db)
        .await?;

        Ok(Self {
            f,
            project_id,
            destination_id,
            environment,
        })
    }

    async fn enable_supersede_pending(&self) {
        sqlx::query!(
            r#"INSERT INTO policies (project_id, name, policy_type, config)
               VALUES ($1, 'collapse-prod', 'supersede_pending', $2)"#,
            self.project_id,
            serde_json::json!({
                "target_environment": self.environment,
                "same_branch_only": false,
                "cancel_in_progress": false,
            }),
        )
        .execute(&self.f.db)
        .await
        .expect("create supersede_pending policy");
    }

    async fn intent(&self, stage_states: serde_json::Value) -> Uuid {
        let id = Uuid::now_v7();
        sqlx::query!(
            r#"INSERT INTO release_intents
                   (id, artifact, annotation_id, project_id, status, stages, stage_states)
               VALUES ($1, $2, $3, $4, 'ACTIVE', $5, $6)"#,
            id,
            Uuid::now_v7(),
            Uuid::now_v7(),
            self.project_id,
            pipeline(),
            stage_states,
        )
        .execute(&self.f.db)
        .await
        .expect("insert intent");
        id
    }

    async fn release(
        &self,
        intent: Uuid,
        stage: &str,
        mode: &str,
        status: &str,
        queued_offset_secs: i64,
    ) -> Uuid {
        let id = Uuid::now_v7();
        sqlx::query!(
            r#"INSERT INTO release_states
                   (release_id, release_intent_id, project_id, destination_id,
                    artifact_id, status, stage_id, mode, queued_at)
               VALUES ($1, $2, $3, $4, $5, $6, $7, $8,
                       now() + ($9 || ' seconds')::interval)"#,
            id,
            intent,
            self.project_id,
            self.destination_id,
            Uuid::now_v7(),
            status,
            stage,
            mode,
            queued_offset_secs.to_string(),
        )
        .execute(&self.f.db)
        .await
        .expect("insert release");
        id
    }

    async fn saved_plan(&self, intent: Uuid, age_days: i32) {
        self.saved_plan_with(intent, age_days, Some(true)).await;
    }

    async fn saved_no_op_plan(&self, intent: Uuid) {
        self.saved_plan_with(intent, 0, Some(false)).await;
    }

    async fn saved_plan_with(&self, intent: Uuid, age_days: i32, has_changes: Option<bool>) {
        sqlx::query!(
            r#"INSERT INTO terraform_plans
                   (release_intent_id, destination_id, work_dir, plan, created_at, has_changes)
               VALUES ($1, $2, '.', '\x00', now() - make_interval(days => $3), $4)"#,
            intent,
            self.destination_id,
            age_days,
            has_changes,
        )
        .execute(&self.f.db)
        .await
        .expect("insert saved plan");
    }

    async fn discard_plan(&self, intent: Uuid) {
        sqlx::query!(
            "DELETE FROM terraform_plans WHERE release_intent_id = $1 AND destination_id = $2",
            intent,
            self.destination_id,
        )
        .execute(&self.f.db)
        .await
        .expect("discard plan");
    }

    async fn set_status(&self, release_id: Uuid, status: &str) {
        sqlx::query!(
            "UPDATE release_states SET status = $2 WHERE release_id = $1",
            release_id,
            status,
        )
        .execute(&self.f.db)
        .await
        .expect("update release");
    }

    async fn status(&self, release_id: Uuid) -> String {
        sqlx::query_scalar!(
            "SELECT status FROM release_states WHERE release_id = $1",
            release_id
        )
        .fetch_one(&self.f.db)
        .await
        .expect("release row")
    }

    async fn set_stage_states(&self, intent: Uuid, stage_states: serde_json::Value) {
        sqlx::query!(
            "UPDATE release_intents SET stage_states = $2 WHERE id = $1",
            intent,
            stage_states,
        )
        .execute(&self.f.db)
        .await
        .expect("update stage states");
    }

    async fn release_state(
        &self,
        release_id: Uuid,
    ) -> forest_server::services::release_event_store::ReleaseState {
        self.f
            .state
            .release_event_store()
            .get_release_state(&release_id)
            .await
            .expect("release state")
    }

    async fn waits(&self, release_id: Uuid) -> bool {
        let state = self.release_state(release_id).await;
        plan_guard::waits_for_outstanding_plan(
            &self.f.db,
            &self.f.state.event_store,
            &self.f.state.nats,
            &self.f.state.policy_registry(),
            &state,
        )
        .await
    }

    async fn wait_reason(&self, release_id: Uuid) -> Option<String> {
        let state = self.release_state(release_id).await;
        plan_guard::wait_reason(&self.f.db, &state).await
    }

    async fn destination_name(&self) -> String {
        sqlx::query_scalar!(
            "SELECT name FROM destinations WHERE id = $1",
            self.destination_id
        )
        .fetch_one(&self.f.db)
        .await
        .expect("destination")
    }

    async fn annotated_intent(
        &self,
        stage_states: serde_json::Value,
        slug: &str,
        branch: &str,
    ) -> Uuid {
        let intent = self.intent(stage_states).await;
        sqlx::query!(
            r#"INSERT INTO annotations
                   (id, slug, artifact_id, metadata, source, context, project_id, ref)
               SELECT ri.annotation_id, $2, ri.artifact, '{}', '{}', '{}', ri.project_id,
                      jsonb_build_object('commit_branch', $3::text)
               FROM release_intents ri WHERE ri.id = $1"#,
            intent,
            format!("{slug}-{}", Uuid::now_v7()),
            branch,
        )
        .execute(&self.f.db)
        .await
        .expect("insert annotation");
        intent
    }

    async fn slug(&self, intent: Uuid) -> String {
        sqlx::query_scalar!(
            "SELECT a.slug FROM release_intents ri JOIN annotations a ON a.id = ri.annotation_id
             WHERE ri.id = $1",
            intent,
        )
        .fetch_one(&self.f.db)
        .await
        .expect("slug")
    }

    async fn plan_stage(&self, intent: Uuid) -> serde_json::Value {
        sqlx::query_scalar!(
            r#"SELECT stage_states->'plan-prod' as "stage!" FROM release_intents WHERE id = $1"#,
            intent,
        )
        .fetch_one(&self.f.db)
        .await
        .expect("plan stage")
    }

    async fn has_saved_plan(&self, intent: Uuid) -> bool {
        sqlx::query_scalar!(
            r#"SELECT EXISTS (SELECT 1 FROM terraform_plans
                WHERE release_intent_id = $1 AND destination_id = $2) as "exists!""#,
            intent,
            self.destination_id,
        )
        .fetch_one(&self.f.db)
        .await
        .expect("saved plan lookup")
    }

    async fn enable_supersede_pending_same_branch(&self) {
        sqlx::query!(
            r#"INSERT INTO policies (project_id, name, policy_type, config)
               VALUES ($1, 'collapse-prod', 'supersede_pending', $2)"#,
            self.project_id,
            serde_json::json!({
                "target_environment": self.environment,
                "same_branch_only": true,
                "cancel_in_progress": false,
            }),
        )
        .execute(&self.f.db)
        .await
        .expect("create supersede_pending policy");
    }

    async fn collapse(&self, candidate: Uuid) -> Verdict {
        supersede::collapse_queue(
            &self.f.state.release_event_store(),
            &self.f.state.policy_registry(),
            &self.f.state.nats,
            candidate,
            self.project_id,
            self.destination_id,
            &self.environment,
        )
        .await
        .expect("collapse queue")
    }

    async fn last_touched(&self, release_id: Uuid, secs_ago: i64) {
        sqlx::query!(
            "UPDATE release_states
                SET updated_at = now() - ($2 || ' seconds')::interval,
                    queued_at = now() - ($2 || ' seconds')::interval
              WHERE release_id = $1",
            release_id,
            secs_ago.to_string(),
        )
        .execute(&self.f.db)
        .await
        .expect("age release");
    }

    async fn waiting_lines(&self, release_id: Uuid) -> i64 {
        sqlx::query_scalar!(
            r#"SELECT count(*) as "count!"
               FROM release_states rs
               JOIN release_logs rl
                 ON rl.release_intent_id = rs.release_intent_id
                AND rl.destination_id = rs.destination_id
               CROSS JOIN jsonb_array_elements(rl.log_lines) line
               WHERE rs.release_id = $1
                 AND rl.release_attempt <> rs.release_id
                 AND rl.sequence = 0
                 AND line->>'line' LIKE 'forest: waiting for release % before planning'"#,
            release_id,
        )
        .fetch_one(&self.f.db)
        .await
        .expect("count log lines")
    }

    async fn evaluate(&self, intent: Uuid) {
        forest_server::intent_coordinator::evaluate(&self.f.state, intent)
            .await
            .expect("evaluate intent");
    }

    async fn sync_approvals(&self, intent: Uuid, actor: Option<&str>) {
        let actor = actor.map(|username| approvals::Decider {
            username: username.into(),
            user_id: None,
        });
        let row = sqlx::query!(
            "SELECT stages, stage_states, status FROM release_intents WHERE id = $1",
            intent,
        )
        .fetch_one(&self.f.db)
        .await
        .expect("load intent");
        let stages = serde_json::from_value(row.stages.expect("stages")).expect("parse stages");
        let states = serde_json::from_value(row.stage_states.expect("stage states"))
            .expect("parse stage states");
        let mut scope = self.f.state.event_store.begin_transaction().await.unwrap();
        approvals::sync_plan_approvals(
            &mut scope,
            intent,
            &stages,
            &states,
            row.status == "ACTIVE",
            actor.as_ref(),
        )
        .await
        .expect("sync approvals");
        scope.commit().await.unwrap();
    }

    async fn approval(&self, intent: Uuid) -> Option<(String, Option<String>, Option<String>)> {
        sqlx::query!(
            "SELECT status, close_reason, resolved_by FROM approvals WHERE intent_id = $1",
            intent,
        )
        .fetch_optional(&self.f.db)
        .await
        .expect("load approval")
        .map(|r| (r.status, r.close_reason, r.resolved_by))
    }

    async fn approval_announcements(&self, intent: Uuid) -> Vec<String> {
        sqlx::query_scalar!(
            "SELECT action FROM org_events
              WHERE resource_type = 'approval' AND resource_id = $1
              ORDER BY sequence",
            format!("{intent}/plan/plan-prod"),
        )
        .fetch_all(&self.f.db)
        .await
        .expect("load approval org events")
    }

    async fn approval_metadata(&self, intent: Uuid) -> Vec<serde_json::Value> {
        sqlx::query_scalar!(
            "SELECT metadata FROM org_events
              WHERE resource_type = 'approval' AND resource_id = $1
              ORDER BY sequence",
            format!("{intent}/plan/plan-prod"),
        )
        .fetch_all(&self.f.db)
        .await
        .expect("load approval org event metadata")
    }

    async fn member(&self) -> (String, String) {
        let username = format!("approver-{}", Uuid::now_v7());
        let tokens = self
            .f
            .users()
            .register(forest_grpc_interface::RegisterRequest {
                username: username.clone(),
                email: format!("{username}@example.com"),
                password: "TestPassword123!".into(),
            })
            .await
            .expect("register user")
            .into_inner();
        let user_id: Uuid = tokens.user.expect("user").user_id.parse().expect("user id");
        sqlx::query!(
            "INSERT INTO organisation_members (organisation_id, user_id)
             SELECT o.id, $2 FROM organisations o
             JOIN projects p ON p.organisation = o.name WHERE p.id = $1",
            self.project_id,
            user_id,
        )
        .execute(&self.f.db)
        .await
        .expect("join organisation");
        (tokens.tokens.expect("tokens").access_token, username)
    }

    async fn decide(&self, token: &str, intent: Uuid, approve: bool) -> Result<(), tonic::Status> {
        let mut releases = self.f.releases();
        if approve {
            releases
                .approve_plan_stage(authed(
                    token,
                    forest_grpc_interface::ApprovePlanStageRequest {
                        release_intent_id: intent.to_string(),
                        stage_id: "plan-prod".into(),
                    },
                ))
                .await
                .map(|_| ())
        } else {
            releases
                .reject_plan_stage(authed(
                    token,
                    forest_grpc_interface::RejectPlanStageRequest {
                        release_intent_id: intent.to_string(),
                        stage_id: "plan-prod".into(),
                        reason: None,
                    },
                ))
                .await
                .map(|_| ())
        }
    }

    async fn parked(&self) -> Uuid {
        let a = self
            .annotated_intent(stage_states(planning(), "PENDING"), "calm-otter", "main")
            .await;
        self.release(a, "plan-prod", "plan", "SUCCEEDED", -60).await;
        self.evaluate(a).await;
        a
    }

    async fn cleanup(&self) {
        let _ = sqlx::query!(
            "UPDATE release_states SET status = 'CANCELLED'
              WHERE project_id = $1 AND status IN ('QUEUED', 'ASSIGNED', 'RUNNING')",
            self.project_id,
        )
        .execute(&self.f.db)
        .await;
        let _ = sqlx::query!(
            "UPDATE release_intents SET status = 'CANCELLED' WHERE project_id = $1",
            self.project_id,
        )
        .execute(&self.f.db)
        .await;
        let _ = sqlx::query!(
            "DELETE FROM terraform_plans WHERE destination_id = $1",
            self.destination_id,
        )
        .execute(&self.f.db)
        .await;
        let _ = sqlx::query!(
            "DELETE FROM policies WHERE project_id = $1",
            self.project_id,
        )
        .execute(&self.f.db)
        .await;
    }
}

async fn a_burst_plan_waits_until_the_earlier_release_applies() -> anyhow::Result<()> {
    let s = Scene::new().await?;

    let a = s.intent(stage_states(approved(), "PENDING")).await;
    s.release(a, "plan-prod", "plan", "SUCCEEDED", -60).await;
    s.saved_plan(a, 0).await;

    let b = s.intent(stage_states(planning(), "PENDING")).await;
    let b_plan = s.release(b, "plan-prod", "plan", "QUEUED", 0).await;

    assert!(
        s.waits(b_plan).await,
        "A's plan is approved but not applied"
    );
    assert!(s.waits(b_plan).await, "re-checking keeps it waiting");
    assert_eq!(
        s.waiting_lines(b_plan).await,
        1,
        "the waiting line is written once, not on every re-check"
    );

    s.set_stage_states(a, stage_states(approved(), "ACTIVE"))
        .await;
    let a_deploy = s.release(a, "deploy-prod", "deploy", "RUNNING", 30).await;
    assert!(s.waits(b_plan).await, "A is applying its plan");

    s.set_status(a_deploy, "SUCCEEDED").await;
    s.discard_plan(a).await;
    assert!(
        !s.waits(b_plan).await,
        "A applied, B plans against fresh state"
    );

    s.cleanup().await;
    Ok(())
}

async fn a_held_plan_is_not_superseded_by_the_deploy_it_waits_for() -> anyhow::Result<()> {
    let s = Scene::new().await?;
    s.enable_supersede_pending().await;

    let a = s.intent(stage_states(approved(), "PENDING")).await;
    s.release(a, "plan-prod", "plan", "SUCCEEDED", -60).await;
    s.saved_plan(a, 0).await;

    let b = s.intent(stage_states(planning(), "PENDING")).await;
    let b_plan = s.release(b, "plan-prod", "plan", "QUEUED", 0).await;
    assert!(s.waits(b_plan).await, "B's plan is held behind A's");

    s.set_stage_states(a, stage_states(approved(), "ACTIVE"))
        .await;
    let a_deploy = s.release(a, "deploy-prod", "deploy", "QUEUED", 30).await;

    assert_eq!(
        s.collapse(a_deploy).await,
        Verdict::Proceed,
        "A's deploy is the only queued deploy"
    );
    assert_eq!(
        s.status(b_plan).await,
        "QUEUED",
        "a queued deploy must not supersede a queued plan"
    );
    assert_eq!(
        s.collapse(b_plan).await,
        Verdict::Proceed,
        "B's plan is the only queued plan"
    );
    assert_eq!(s.status(b_plan).await, "QUEUED");
    assert_eq!(s.status(a_deploy).await, "QUEUED");

    s.set_status(a_deploy, "SUCCEEDED").await;
    s.discard_plan(a).await;
    assert!(
        !s.waits(b_plan).await,
        "B plans once A's deploy has finished"
    );

    s.cleanup().await;
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
async fn queued_plans_still_collapse_to_the_newest_plan(db: sqlx::PgPool) -> anyhow::Result<()> {
    // Supersession wakes the scheduler. These synthetic intents have no
    // annotation to execute, so observe the queue without a live dispatcher.
    let s = Scene::in_fixture(isolated_fixture(db, None).await?, "forest", "terraform").await?;
    s.enable_supersede_pending().await;

    let b = s.intent(stage_states(planning(), "PENDING")).await;
    let b_plan = s.release(b, "plan-prod", "plan", "QUEUED", 0).await;
    let c = s.intent(stage_states(planning(), "PENDING")).await;
    let c_plan = s.release(c, "plan-prod", "plan", "QUEUED", 10).await;

    assert_eq!(s.collapse(b_plan).await, Verdict::Superseded);
    assert_eq!(s.status(b_plan).await, "SUPERSEDED");
    assert_eq!(s.status(c_plan).await, "QUEUED");

    s.cleanup().await;
    Ok(())
}

async fn an_earlier_plan_in_flight_holds_a_later_one() -> anyhow::Result<()> {
    let s = Scene::new().await?;

    let a = s.intent(stage_states(planning(), "PENDING")).await;
    let a_plan = s.release(a, "plan-prod", "plan", "QUEUED", -10).await;
    let b = s.intent(stage_states(planning(), "PENDING")).await;
    let b_plan = s.release(b, "plan-prod", "plan", "QUEUED", 0).await;

    assert!(!s.waits(a_plan).await, "the earlier plan goes first");
    assert!(s.waits(b_plan).await, "the later plan waits for it");

    s.set_status(a_plan, "RUNNING").await;
    assert!(s.waits(b_plan).await, "still waiting while A plans");

    s.set_status(a_plan, "SUCCEEDED").await;
    s.saved_plan(a, 0).await;
    s.set_stage_states(a, stage_states(approved(), "PENDING"))
        .await;
    assert!(
        s.waits(b_plan).await,
        "then waiting for A to apply the plan it saved and had approved"
    );

    s.cleanup().await;
    Ok(())
}

fn awaiting_approval() -> serde_json::Value {
    serde_json::json!({ "status": "ACTIVE", "approval_status": "AWAITING_APPROVAL" })
}

#[tokio::test(flavor = "multi_thread")]
async fn proposed_plans_never_approve_or_deploy_even_with_a_deploy_stage() -> anyhow::Result<()> {
    let s = Scene::new().await?;
    let (token, _) = s.member().await;
    let intent = s
        .annotated_intent(
            stage_states(awaiting_approval(), "PENDING"),
            "proposed",
            "main",
        )
        .await;
    sqlx::query(
        "UPDATE annotations SET metadata = '{\"forest_pr_preview\":\"hubspot\"}'
         WHERE id = (SELECT annotation_id FROM release_intents WHERE id = $1)",
    )
    .bind(intent)
    .execute(&s.f.db)
    .await?;
    let denial = s.decide(&token, intent, true).await.unwrap_err();
    assert_eq!(denial.code(), tonic::Code::FailedPrecondition);
    assert!(denial.message().contains("proposed"));
    s.set_stage_states(intent, stage_states(planning(), "PENDING"))
        .await;
    sqlx::query(
        "UPDATE release_intents SET stages = jsonb_set(stages, '{plan-prod,auto_approve}', 'true'),
         stage_states = jsonb_set(stage_states, '{deploy-dev,status}', '\"SUCCEEDED\"') WHERE id = $1",
    )
    .bind(intent)
    .execute(&s.f.db)
    .await?;
    s.release(intent, "plan-prod", "plan", "SUCCEEDED", -1)
        .await;
    s.evaluate(intent).await;
    let plan = s.plan_stage(intent).await;
    assert_eq!(plan["status"], "SUCCEEDED");
    assert!(plan["approval_status"].is_null());
    assert!(s.approval(intent).await.is_none());
    let deploy: String = sqlx::query_scalar(
        "SELECT stage_states #>> '{deploy-prod,status}' FROM release_intents WHERE id = $1",
    )
    .bind(intent)
    .fetch_one(&s.f.db)
    .await?;
    assert_eq!(deploy, "SKIPPED");
    s.cleanup().await;
    Ok(())
}

async fn parked_no_op_plans_never_hold_a_new_plan() -> anyhow::Result<()> {
    let s = Scene::new().await?;

    let mut parked = Vec::new();
    for i in 0..4 {
        let a = s.intent(stage_states(awaiting_approval(), "PENDING")).await;
        s.release(a, "plan-prod", "plan", "SUCCEEDED", -3600 + i)
            .await;
        s.saved_no_op_plan(a).await;
        parked.push(a);
    }

    let b = s.intent(stage_states(planning(), "PENDING")).await;
    let b_plan = s.release(b, "plan-prod", "plan", "QUEUED", 0).await;

    assert_eq!(s.wait_reason(b_plan).await, None);
    assert!(
        !s.waits(b_plan).await,
        "four parked 'No changes' plans must not hold the destination"
    );
    assert_eq!(s.waiting_lines(b_plan).await, 0);
    for a in parked {
        let stage = s.plan_stage(a).await;
        assert_eq!(stage["stale_by"], serde_json::json!(b.to_string()));
        assert_eq!(stage["approval_status"], "AWAITING_APPROVAL");
        assert!(
            stage["error_message"]
                .as_str()
                .is_some_and(|m| m.starts_with("stale: release ")),
            "{stage}"
        );
        assert!(
            !s.has_saved_plan(a).await,
            "the stale plan file is discarded"
        );
    }

    s.cleanup().await;
    Ok(())
}

async fn an_approved_no_op_plan_does_not_hold() -> anyhow::Result<()> {
    let s = Scene::new().await?;

    let a = s.intent(stage_states(approved(), "PENDING")).await;
    s.release(a, "plan-prod", "plan", "SUCCEEDED", -60).await;
    s.saved_no_op_plan(a).await;

    let b = s.intent(stage_states(planning(), "PENDING")).await;
    let b_plan = s.release(b, "plan-prod", "plan", "QUEUED", 0).await;

    assert!(!s.waits(b_plan).await);
    assert!(
        s.has_saved_plan(a).await,
        "an approved plan is left for its own deploy to apply"
    );

    s.cleanup().await;
    Ok(())
}

async fn a_plan_saved_before_changes_were_recorded_still_holds() -> anyhow::Result<()> {
    let s = Scene::new().await?;

    let a = s.intent(stage_states(approved(), "PENDING")).await;
    s.release(a, "plan-prod", "plan", "SUCCEEDED", -60).await;
    s.saved_plan_with(a, 0, None).await;

    let b = s.intent(stage_states(planning(), "PENDING")).await;
    let b_plan = s.release(b, "plan-prod", "plan", "QUEUED", 0).await;

    assert!(s.waits(b_plan).await);

    s.cleanup().await;
    Ok(())
}

async fn an_unapproved_older_plan_is_marked_stale_without_a_policy() -> anyhow::Result<()> {
    let s = Scene::new().await?;

    let a = s
        .annotated_intent(
            stage_states(awaiting_approval(), "PENDING"),
            "old-otter",
            "main",
        )
        .await;
    s.release(a, "plan-prod", "plan", "SUCCEEDED", -60).await;
    s.saved_plan(a, 0).await;

    let b = s
        .annotated_intent(stage_states(planning(), "PENDING"), "new-heron", "main")
        .await;
    let b_plan = s.release(b, "plan-prod", "plan", "QUEUED", 0).await;

    assert!(!s.waits(b_plan).await, "B plans at once");

    let b_slug = s.slug(b).await;
    let dest = s.destination_name().await;
    let stage = s.plan_stage(a).await;
    assert_eq!(stage["status"], "ACTIVE");
    assert_eq!(
        stage["error_message"],
        serde_json::json!(plan_guard::stale_reason(&b_slug, &dest))
    );
    assert!(!s.has_saved_plan(a).await);

    assert!(!s.waits(b_plan).await, "re-checking changes nothing");

    s.cleanup().await;
    Ok(())
}

async fn an_unapproved_older_plan_is_superseded_under_the_policy() -> anyhow::Result<()> {
    let s = Scene::new().await?;
    s.enable_supersede_pending().await;

    let a = s
        .annotated_intent(
            stage_states(awaiting_approval(), "PENDING"),
            "old-otter",
            "main",
        )
        .await;
    s.release(a, "plan-prod", "plan", "SUCCEEDED", -60).await;
    s.saved_plan(a, 0).await;

    let b = s
        .annotated_intent(
            stage_states(planning(), "PENDING"),
            "new-heron",
            "renovate/x",
        )
        .await;
    let b_plan = s.release(b, "plan-prod", "plan", "QUEUED", 0).await;

    assert!(!s.waits(b_plan).await);

    let b_slug = s.slug(b).await;
    let dest = s.destination_name().await;
    let stage = s.plan_stage(a).await;
    assert_eq!(stage["status"], "SUPERSEDED");
    assert!(stage.get("approval_status").is_none(), "{stage}");
    assert_eq!(
        stage["error_message"],
        serde_json::json!(plan_guard::superseded_reason(
            &b_slug,
            &dest,
            "collapse-prod"
        ))
    );
    assert!(!s.has_saved_plan(a).await);

    s.cleanup().await;
    Ok(())
}

async fn a_same_branch_policy_only_marks_another_branch_stale() -> anyhow::Result<()> {
    let s = Scene::new().await?;
    s.enable_supersede_pending_same_branch().await;

    let same = s
        .annotated_intent(stage_states(awaiting_approval(), "PENDING"), "same", "main")
        .await;
    s.release(same, "plan-prod", "plan", "SUCCEEDED", -60).await;
    s.saved_plan(same, 0).await;
    let other = s
        .annotated_intent(
            stage_states(awaiting_approval(), "PENDING"),
            "other",
            "feature/y",
        )
        .await;
    s.release(other, "plan-prod", "plan", "SUCCEEDED", -50)
        .await;
    s.saved_plan(other, 0).await;

    let b = s
        .annotated_intent(stage_states(planning(), "PENDING"), "newest", "main")
        .await;
    let b_plan = s.release(b, "plan-prod", "plan", "QUEUED", 0).await;

    assert!(!s.waits(b_plan).await);
    assert_eq!(s.plan_stage(same).await["status"], "SUPERSEDED");
    let other_stage = s.plan_stage(other).await;
    assert_eq!(other_stage["status"], "ACTIVE");
    assert_eq!(other_stage["stale_by"], serde_json::json!(b.to_string()));

    s.cleanup().await;
    Ok(())
}

async fn the_wait_names_the_release_holding_the_destination() -> anyhow::Result<()> {
    let s = Scene::new().await?;

    let a = s
        .annotated_intent(stage_states(approved(), "PENDING"), "brave-otter", "main")
        .await;
    s.release(a, "plan-prod", "plan", "SUCCEEDED", -60).await;
    s.saved_plan(a, 0).await;

    let b = s.intent(stage_states(planning(), "PENDING")).await;
    let b_plan = s.release(b, "plan-prod", "plan", "QUEUED", 0).await;

    let a_slug = s.slug(a).await;
    let dest = s.destination_name().await;
    assert_eq!(
        s.wait_reason(b_plan).await,
        Some(format!(
            "waiting for release {a_slug} to apply its plan for {dest} before planning"
        ))
    );
    assert_eq!(
        s.plan_stage(a).await,
        approved(),
        "showing the wait changes nothing"
    );

    s.cleanup().await;
    Ok(())
}

async fn a_plan_older_than_the_prune_age_does_not_block() -> anyhow::Result<()> {
    let s = Scene::new().await?;

    let a = s.intent(stage_states(approved(), "PENDING")).await;
    s.release(a, "plan-prod", "plan", "SUCCEEDED", -60).await;
    s.saved_plan(a, 8).await;

    let b = s.intent(stage_states(planning(), "PENDING")).await;
    let b_plan = s.release(b, "plan-prod", "plan", "QUEUED", 0).await;

    assert!(
        !s.waits(b_plan).await,
        "a plan past the 7-day prune age never holds, even if no save has pruned it yet"
    );

    s.cleanup().await;
    Ok(())
}

async fn a_rejected_plan_does_not_hold_up_the_next_one() -> anyhow::Result<()> {
    let s = Scene::new().await?;

    let a = s
        .intent(stage_states(
            serde_json::json!({ "status": "FAILED", "approval_status": "REJECTED" }),
            "CANCELLED",
        ))
        .await;
    s.release(a, "plan-prod", "plan", "SUCCEEDED", -60).await;
    s.saved_plan(a, 0).await;

    let b = s.intent(stage_states(planning(), "PENDING")).await;
    let b_plan = s.release(b, "plan-prod", "plan", "QUEUED", 0).await;

    assert!(
        !s.waits(b_plan).await,
        "a rejected plan keeps its row until pruned but will never be applied"
    );
    assert_eq!(s.waiting_lines(b_plan).await, 0);

    s.cleanup().await;
    Ok(())
}

async fn a_deploy_release_never_waits() -> anyhow::Result<()> {
    let s = Scene::new().await?;

    let a = s.intent(stage_states(approved(), "PENDING")).await;
    s.release(a, "plan-prod", "plan", "SUCCEEDED", -60).await;
    s.saved_plan(a, 0).await;

    let b = s.intent(stage_states(approved(), "ACTIVE")).await;
    let b_deploy = s.release(b, "deploy-prod", "deploy", "QUEUED", 0).await;

    assert!(
        !s.waits(b_deploy).await,
        "a deploy stage applies its own approved plan"
    );

    s.cleanup().await;
    Ok(())
}

async fn a_destination_that_saves_no_plans_never_waits() -> anyhow::Result<()> {
    let s = Scene::with_type("forest", "kubernetes").await?;

    let a = s.intent(stage_states(planning(), "PENDING")).await;
    s.release(a, "plan-prod", "plan", "RUNNING", -10).await;
    let b = s.intent(stage_states(planning(), "PENDING")).await;
    let b_plan = s.release(b, "plan-prod", "plan", "QUEUED", 0).await;

    assert!(!s.waits(b_plan).await);

    s.cleanup().await;
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
async fn held_plans_cannot_crowd_other_releases_out_of_the_sweep(
    db: sqlx::PgPool,
) -> anyhow::Result<()> {
    // Keep both projects in the same global sweep, without other tests or the
    // live scheduler competing for its slots.
    let f = isolated_fixture(db, None).await?;
    let s = Scene::in_fixture(f.clone(), "forest", "terraform").await?;
    let other = Scene::in_fixture(f, "forest", "kubernetes").await?;

    let a = s.intent(stage_states(approved(), "PENDING")).await;
    s.release(a, "plan-prod", "plan", "SUCCEEDED", -7200).await;
    s.saved_plan(a, 0).await;

    let mut held = Vec::new();
    for i in 0..12 {
        let b = s.intent(stage_states(planning(), "PENDING")).await;
        let b_plan = s.release(b, "plan-prod", "plan", "QUEUED", 0).await;
        s.last_touched(b_plan, 3600 - i).await;
        held.push(b_plan);
    }

    let o = other.intent(stage_states(approved(), "ACTIVE")).await;
    let other_deploy = other.release(o, "deploy-prod", "deploy", "QUEUED", 0).await;
    other.last_touched(other_deploy, 60).await;

    for b_plan in &held {
        assert!(s.waits(*b_plan).await, "every B is held behind A");
    }

    let picked: Vec<Uuid> =
        s.f.state
            .release_event_store()
            .pick_queued_releases(10)
            .await?
            .into_iter()
            .map(|r| r.release_id)
            .collect();
    assert!(
        picked.contains(&other_deploy),
        "another project's queued release is still swept while older plans are held"
    );

    s.cleanup().await;
    other.cleanup().await;
    Ok(())
}

async fn a_parked_plan_is_an_approval_until_it_goes_stale() -> anyhow::Result<()> {
    let s = Scene::new().await?;

    let a = s
        .annotated_intent(stage_states(planning(), "PENDING"), "old-otter", "main")
        .await;
    s.release(a, "plan-prod", "plan", "SUCCEEDED", -60).await;
    s.saved_plan(a, 0).await;

    s.evaluate(a).await;
    assert_eq!(
        s.plan_stage(a).await["approval_status"],
        "AWAITING_APPROVAL"
    );
    assert_eq!(s.approval(a).await, Some(("open".into(), None, None)));
    s.evaluate(a).await;
    assert_eq!(s.approval_announcements(a).await, ["requested"]);

    let b = s
        .annotated_intent(stage_states(planning(), "PENDING"), "new-heron", "main")
        .await;
    let b_plan = s.release(b, "plan-prod", "plan", "QUEUED", 0).await;
    assert!(!s.waits(b_plan).await);

    assert_eq!(
        s.approval(a).await,
        Some(("closed".into(), Some("stale".into()), None))
    );
    assert_eq!(s.approval_announcements(a).await, ["requested", "closed"]);

    s.cleanup().await;
    Ok(())
}

async fn an_approval_names_who_approved_it() -> anyhow::Result<()> {
    let s = Scene::new().await?;

    let a = s.intent(stage_states(awaiting_approval(), "PENDING")).await;
    s.sync_approvals(a, None).await;
    assert_eq!(s.approval(a).await, Some(("open".into(), None, None)));

    s.set_stage_states(a, stage_states(approved(), "PENDING"))
        .await;
    s.sync_approvals(a, Some("kjuulh")).await;
    s.sync_approvals(a, Some("someone-else")).await;
    assert_eq!(
        s.approval(a).await,
        Some(("approved".into(), None, Some("kjuulh".into())))
    );
    assert_eq!(s.approval_announcements(a).await, ["requested", "approved"]);

    s.cleanup().await;
    Ok(())
}

async fn an_auto_approved_plan_records_no_approval() -> anyhow::Result<()> {
    let s = Scene::new().await?;

    let a = s.intent(stage_states(approved(), "PENDING")).await;
    s.sync_approvals(a, None).await;
    assert_eq!(s.approval(a).await, None);

    s.cleanup().await;
    Ok(())
}

async fn a_parked_plan_superseded_under_the_policy_closes_as_superseded() -> anyhow::Result<()> {
    let s = Scene::new().await?;
    s.enable_supersede_pending().await;

    let a = s
        .annotated_intent(stage_states(planning(), "PENDING"), "old-otter", "main")
        .await;
    s.release(a, "plan-prod", "plan", "SUCCEEDED", -60).await;
    s.saved_plan(a, 0).await;
    s.evaluate(a).await;

    let b = s
        .annotated_intent(
            stage_states(planning(), "PENDING"),
            "new-heron",
            "renovate/x",
        )
        .await;
    let b_plan = s.release(b, "plan-prod", "plan", "QUEUED", 0).await;
    assert!(!s.waits(b_plan).await);

    assert_eq!(
        s.approval(a).await,
        Some(("closed".into(), Some("superseded".into()), None))
    );
    let metadata = s.approval_metadata(a).await;
    assert_eq!(metadata.len(), 2);
    assert_eq!(metadata[0]["intent_id"], serde_json::json!(a.to_string()));
    assert_eq!(metadata[0]["stage_id"], "plan-prod");
    assert_eq!(metadata[1]["reason"], "superseded");

    s.cleanup().await;
    Ok(())
}

async fn replaying_an_approval_neither_moves_it_back_nor_announces() -> anyhow::Result<()> {
    use forest_server::domains::approval::{ApprovalEvent, CloseReason};

    let s = Scene::new().await?;
    let a = s.intent(stage_states(awaiting_approval(), "PENDING")).await;
    s.sync_approvals(a, None).await;

    let id = format!("{a}/plan/plan-prod");
    let closed = ApprovalEvent::Closed {
        reason: CloseReason::Cancelled,
        at: chrono::Utc::now(),
    };
    let mut conn = s.f.db.acquire().await?;
    approvals::apply_approval(&id, 2, &closed, &mut conn).await?;
    approvals::apply_approval(&id, 2, &closed, &mut conn).await?;
    let requested = ApprovalEvent::Requested {
        kind: Default::default(),
        organisation: "ignored".into(),
        project: "ignored".into(),
        intent_id: a,
        stage_id: "plan-prod".into(),
        environment: "prod".into(),
        release_slug: None,
        approvers: vec![],
        requested_at: chrono::Utc::now(),
    };
    approvals::apply_approval(&id, 1, &requested, &mut conn).await?;

    assert_eq!(
        s.approval(a).await,
        Some(("closed".into(), Some("cancelled".into()), None))
    );
    assert_eq!(s.approval_announcements(a).await, ["requested"]);

    s.cleanup().await;
    Ok(())
}

async fn approving_and_rejecting_record_who_decided() -> anyhow::Result<()> {
    let s = Scene::new().await?;
    let (token, username) = s.member().await;

    let a = s.parked().await;
    s.decide(&token, a, true).await?;
    assert_eq!(
        s.approval(a).await,
        Some(("approved".into(), None, Some(username.clone())))
    );
    assert_eq!(
        s.plan_stage(a).await["approved_by"],
        serde_json::json!(username)
    );
    assert_eq!(
        s.approval_metadata(a).await[1]["by"],
        serde_json::json!(username)
    );
    let by_user_id = sqlx::query_scalar!(
        "SELECT resolved_by_user_id FROM approvals WHERE intent_id = $1",
        a,
    )
    .fetch_one(&s.f.db)
    .await?;
    assert!(by_user_id.is_some());

    let b = s.parked().await;
    s.decide(&token, b, false).await?;
    assert_eq!(
        s.approval(b).await,
        Some(("rejected".into(), None, Some(username)))
    );

    s.cleanup().await;
    Ok(())
}

async fn a_refused_approval_records_nothing() -> anyhow::Result<()> {
    let s = Scene::new().await?;
    let (token, _) = s.member().await;

    let a = s.parked().await;
    let mut stage = s.plan_stage(a).await;
    stage["stale_by"] = serde_json::json!(Uuid::now_v7().to_string());
    s.set_stage_states(a, stage_states(stage, "PENDING")).await;

    let refused = s.decide(&token, a, true).await.expect_err("a stale plan");
    assert_eq!(refused.code(), tonic::Code::FailedPrecondition);
    assert_eq!(s.approval(a).await, Some(("open".into(), None, None)));
    assert_eq!(s.approval_announcements(a).await, ["requested"]);

    s.cleanup().await;
    Ok(())
}

async fn a_deploy_waiting_on_an_approval_policy_is_an_approval_until_approved() -> anyhow::Result<()>
{
    let s = Scene::new().await?;
    let policy_id = sqlx::query_scalar!(
        r#"INSERT INTO policies (project_id, name, policy_type, config)
           VALUES ($1, 'two-eyes', 'approval', $2) RETURNING id"#,
        s.project_id,
        serde_json::json!({ "target_environment": s.environment, "required_approvals": 1 }),
    )
    .fetch_one(&s.f.db)
    .await?;
    let a = Uuid::now_v7();
    sqlx::query!(
        r#"INSERT INTO release_intents
               (id, artifact, annotation_id, project_id, status, stages, stage_states)
           VALUES ($1, $2, $3, $4, 'ACTIVE', $5, $6)"#,
        a,
        Uuid::now_v7(),
        Uuid::now_v7(),
        s.project_id,
        serde_json::json!({
            "deploy": { "type": "deploy", "environment": s.environment, "depends_on": [] }
        }),
        serde_json::json!({ "deploy": { "status": "PENDING" } }),
    )
    .execute(&s.f.db)
    .await?;
    let id = format!("{a}/policy/{}", s.environment);
    let row = |db: sqlx::PgPool, id: String| async move {
        sqlx::query!(
            "SELECT kind, stage_id, status, resolved_by FROM approvals WHERE id = $1",
            id,
        )
        .fetch_optional(&db)
        .await
        .expect("load approval")
        .map(|r| (r.kind, r.stage_id, r.status, r.resolved_by))
    };

    s.evaluate(a).await;
    s.evaluate(a).await;
    assert_eq!(
        row(s.f.db.clone(), id.clone()).await,
        Some(("policy".into(), "deploy".into(), "open".into(), None))
    );

    sqlx::query!(
        "INSERT INTO approval_decisions
             (release_intent_id, policy_id, target_environment, user_id, username, decision)
         VALUES ($1, $2, $3, $4, 'reviewer', 'approved')",
        a,
        policy_id,
        s.environment,
        Uuid::now_v7(),
    )
    .execute(&s.f.db)
    .await?;
    s.evaluate(a).await;

    assert_eq!(
        row(s.f.db.clone(), id.clone()).await,
        Some((
            "policy".into(),
            "deploy".into(),
            "approved".into(),
            Some("reviewer".into())
        ))
    );
    let actions = sqlx::query_scalar!(
        "SELECT action FROM org_events WHERE resource_type = 'approval' AND resource_id = $1
          ORDER BY sequence",
        id,
    )
    .fetch_all(&s.f.db)
    .await?;
    assert_eq!(actions, ["requested", "approved"]);
    let kinds = sqlx::query_scalar!(
        r#"SELECT metadata->>'kind' AS "kind!" FROM org_events
            WHERE resource_type = 'approval' AND resource_id = $1"#,
        id,
    )
    .fetch_all(&s.f.db)
    .await?;
    assert_eq!(kinds, ["policy", "policy"]);

    s.cleanup().await;
    Ok(())
}

async fn a_rejection_leaves_a_policy_wait_open_and_disabling_the_policy_waives_it()
-> anyhow::Result<()> {
    let s = Scene::new().await?;
    let policy_id = sqlx::query_scalar!(
        r#"INSERT INTO policies (project_id, name, policy_type, config)
           VALUES ($1, 'two-eyes', 'approval', $2) RETURNING id"#,
        s.project_id,
        serde_json::json!({ "target_environment": s.environment, "required_approvals": 1 }),
    )
    .fetch_one(&s.f.db)
    .await?;
    let a = Uuid::now_v7();
    sqlx::query!(
        r#"INSERT INTO release_intents
               (id, artifact, annotation_id, project_id, status, stages, stage_states)
           VALUES ($1, $2, $3, $4, 'ACTIVE', $5, $6)"#,
        a,
        Uuid::now_v7(),
        Uuid::now_v7(),
        s.project_id,
        serde_json::json!({
            "deploy": { "type": "deploy", "environment": s.environment, "depends_on": [] }
        }),
        serde_json::json!({ "deploy": { "status": "PENDING" } }),
    )
    .execute(&s.f.db)
    .await?;
    let id = format!("{a}/policy/{}", s.environment);
    let status = |db: sqlx::PgPool, id: String| async move {
        sqlx::query!(
            "SELECT status, close_reason, resolved_by FROM approvals WHERE id = $1",
            id,
        )
        .fetch_one(&db)
        .await
        .map(|r| (r.status, r.close_reason, r.resolved_by))
        .expect("load approval")
    };

    s.evaluate(a).await;
    sqlx::query!(
        "INSERT INTO approval_decisions
             (release_intent_id, policy_id, target_environment, user_id, username, decision)
         VALUES ($1, $2, $3, $4, 'reviewer', 'rejected')",
        a,
        policy_id,
        s.environment,
        Uuid::now_v7(),
    )
    .execute(&s.f.db)
    .await?;
    s.evaluate(a).await;
    assert_eq!(
        status(s.f.db.clone(), id.clone()).await,
        ("open".into(), None, None)
    );

    sqlx::query!(
        "UPDATE policies SET enabled = false WHERE id = $1",
        policy_id
    )
    .execute(&s.f.db)
    .await?;
    s.evaluate(a).await;
    assert_eq!(
        status(s.f.db.clone(), id.clone()).await,
        ("closed".into(), Some("waived".into()), None)
    );

    s.cleanup().await;
    Ok(())
}

async fn members_read_their_organisations_approvals_and_no_one_elses() -> anyhow::Result<()> {
    use forest_grpc_interface::approval_service_client::ApprovalServiceClient;

    let s = Scene::new().await?;
    let other = Scene::new().await?;
    let (token, _) = s.member().await;
    let (outsider, _) = other.member().await;
    let org = sqlx::query_scalar!(
        "SELECT organisation FROM projects WHERE id = $1",
        s.project_id,
    )
    .fetch_one(&s.f.db)
    .await?;
    let a = s.parked().await;
    let id = format!("{a}/plan/plan-prod");
    let mut client = ApprovalServiceClient::new(s.f.channel.clone());

    let got = client
        .get_approval(authed(
            &token,
            forest_grpc_interface::GetApprovalRequest {
                organisation: org.clone(),
                id: id.clone(),
            },
        ))
        .await?
        .into_inner()
        .approval
        .expect("approval");
    assert_eq!(
        (
            got.kind.as_str(),
            got.status.as_str(),
            got.stage_id.as_str()
        ),
        ("plan", "open", "plan-prod")
    );
    assert_eq!(got.release_intent_id, a.to_string());
    assert_eq!(
        (got.author_user_id.as_str(), got.author_attribution.as_str()),
        ("", "")
    );

    let author = Uuid::now_v7();
    sqlx::query!(
        "UPDATE annotations SET source = jsonb_build_object('user_id', $2::text), actor_type = 'user'
          WHERE id = (SELECT annotation_id FROM release_intents WHERE id = $1)",
        a,
        author.to_string(),
    )
    .execute(&s.f.db)
    .await?;
    let get = |id: String| {
        let mut client = client.clone();
        let req = authed(
            &token,
            forest_grpc_interface::GetApprovalRequest {
                organisation: org.clone(),
                id,
            },
        );
        async move {
            client
                .get_approval(req)
                .await
                .map(|r| r.into_inner().approval.expect("approval"))
        }
    };
    let got = get(id.clone()).await?;
    assert_eq!(
        (got.author_user_id.as_str(), got.author_attribution.as_str()),
        (author.to_string().as_str(), "actor")
    );
    let listed = client
        .clone()
        .list_approvals(authed(
            &token,
            forest_grpc_interface::ListApprovalsRequest {
                organisation: org.clone(),
                release_intent_ids: vec![a.to_string()],
                ..Default::default()
            },
        ))
        .await?
        .into_inner()
        .approvals;
    assert_eq!(listed[0].author_user_id, author.to_string());
    sqlx::query!(
        r#"UPDATE annotations SET metadata = '{"forest.author.github_login": "renovate[bot]"}'
          WHERE id = (SELECT annotation_id FROM release_intents WHERE id = $1)"#,
        a,
    )
    .execute(&s.f.db)
    .await?;
    let got = get(id.clone()).await?;
    assert_eq!(
        (got.author_user_id.as_str(), got.author_attribution.as_str()),
        ("", "")
    );

    let listed = client
        .list_approvals(authed(
            &token,
            forest_grpc_interface::ListApprovalsRequest {
                organisation: org.clone(),
                open_only: true,
                ..Default::default()
            },
        ))
        .await?
        .into_inner()
        .approvals;
    assert_eq!(
        listed.iter().map(|a| a.id.as_str()).collect::<Vec<_>>(),
        [id.as_str()]
    );

    let by_approver = client
        .list_approvals(authed(
            &token,
            forest_grpc_interface::ListApprovalsRequest {
                organisation: org.clone(),
                approver_user_id: Uuid::now_v7().to_string(),
                ..Default::default()
            },
        ))
        .await?
        .into_inner()
        .approvals;
    assert!(by_approver.is_empty());

    let denied = client
        .get_approval(authed(
            &outsider,
            forest_grpc_interface::GetApprovalRequest {
                organisation: org.clone(),
                id,
            },
        ))
        .await
        .expect_err("another organisation's member");
    assert_eq!(denied.code(), tonic::Code::PermissionDenied);

    let other_org = sqlx::query_scalar!(
        "SELECT organisation FROM projects WHERE id = $1",
        other.project_id,
    )
    .fetch_one(&other.f.db)
    .await?;
    let cross = client
        .get_approval(authed(
            &outsider,
            forest_grpc_interface::GetApprovalRequest {
                organisation: other_org.clone(),
                id: format!("{a}/plan/plan-prod"),
            },
        ))
        .await
        .expect_err("another organisation's approval under one's own organisation");
    assert_eq!(cross.code(), tonic::Code::NotFound);
    let own = client
        .list_approvals(authed(
            &outsider,
            forest_grpc_interface::ListApprovalsRequest {
                organisation: other_org,
                ..Default::default()
            },
        ))
        .await?
        .into_inner()
        .approvals;
    assert!(own.is_empty(), "{own:?}");

    let b = s.parked().await;
    let only_b = client
        .list_approvals(authed(
            &token,
            forest_grpc_interface::ListApprovalsRequest {
                organisation: org.clone(),
                release_intent_ids: vec![b.to_string()],
                ..Default::default()
            },
        ))
        .await?
        .into_inner()
        .approvals;
    assert_eq!(
        only_b
            .iter()
            .map(|a| a.release_intent_id.as_str())
            .collect::<Vec<_>>(),
        [b.to_string().as_str()]
    );
    let newest = client
        .list_approvals(authed(
            &token,
            forest_grpc_interface::ListApprovalsRequest {
                organisation: org.clone(),
                project: "agent-gateway".into(),
                limit: 1,
                ..Default::default()
            },
        ))
        .await?
        .into_inner()
        .approvals;
    assert_eq!(newest.len(), 1);
    assert_eq!(newest[0].release_intent_id, b.to_string());

    for bad in [
        forest_grpc_interface::ListApprovalsRequest {
            organisation: org.clone(),
            approver_user_id: "not-a-uuid".into(),
            ..Default::default()
        },
        forest_grpc_interface::ListApprovalsRequest {
            organisation: org.clone(),
            limit: -1,
            ..Default::default()
        },
        forest_grpc_interface::ListApprovalsRequest {
            organisation: org.clone(),
            release_intent_ids: vec!["nope".into()],
            ..Default::default()
        },
    ] {
        let refused = client
            .list_approvals(authed(&token, bad))
            .await
            .expect_err("invalid request");
        assert_eq!(refused.code(), tonic::Code::InvalidArgument);
    }

    s.cleanup().await;
    other.cleanup().await;
    Ok(())
}

async fn a_wait_tells_the_approvers_its_stage_or_policy_names() -> anyhow::Result<()> {
    let s = Scene::new().await?;
    let (_, member) = s.member().await;
    let (_, admin) = s.member().await;
    sqlx::query!(
        "UPDATE organisation_members SET role = 'admin'
          WHERE user_id = (SELECT id FROM users WHERE username = $1)",
        admin,
    )
    .execute(&s.f.db)
    .await?;
    let ids = |names: Vec<String>, db: sqlx::PgPool| async move {
        let mut ids = sqlx::query_scalar!("SELECT id FROM users WHERE username = ANY($1)", &names)
            .fetch_all(&db)
            .await
            .expect("user ids");
        ids.sort();
        ids
    };
    let approvers_of = |id: String, db: sqlx::PgPool| async move {
        sqlx::query_scalar!("SELECT approvers FROM approvals WHERE id = $1", id)
            .fetch_one(&db)
            .await
            .expect("approval")
    };
    let other = Scene::new().await?;
    let (_, outsider) = other.member().await;

    let plan = Uuid::now_v7();
    sqlx::query!(
        r#"INSERT INTO release_intents
               (id, artifact, annotation_id, project_id, status, stages, stage_states)
           VALUES ($1, $2, $3, $4, 'ACTIVE', $5, $6)"#,
        plan,
        Uuid::now_v7(),
        Uuid::now_v7(),
        s.project_id,
        serde_json::json!({
            "plan-prod": {
                "type": "plan", "environment": "prod", "depends_on": [],
                "approvers": [member, "admins", "left-the-org", outsider]
            }
        }),
        serde_json::json!({ "plan-prod": { "status": "ACTIVE" } }),
    )
    .execute(&s.f.db)
    .await?;
    s.release(plan, "plan-prod", "plan", "SUCCEEDED", -60).await;
    s.evaluate(plan).await;
    assert_eq!(
        approvers_of(format!("{plan}/plan/plan-prod"), s.f.db.clone()).await,
        ids(vec![member.clone(), admin.clone()], s.f.db.clone()).await
    );
    sqlx::query!(
        "UPDATE organisation_members SET role = 'member'
          WHERE user_id = (SELECT id FROM users WHERE username = $1)",
        admin,
    )
    .execute(&s.f.db)
    .await?;
    s.evaluate(plan).await;
    assert_eq!(
        approvers_of(format!("{plan}/plan/plan-prod"), s.f.db.clone()).await,
        ids(vec![member.clone(), admin.clone()], s.f.db.clone()).await,
        "a recorded request keeps the approvers it was made with"
    );

    for (name, enabled, config) in [
        (
            "two-eyes",
            true,
            serde_json::json!({
                "target_environment": s.environment,
                "required_approvals": 1,
                "approvers": [member],
            }),
        ),
        (
            "admin-eyes",
            true,
            serde_json::json!({
                "target_environment": s.environment,
                "required_approvals": 1,
                "approvers": [admin],
            }),
        ),
        (
            "nulled",
            true,
            serde_json::json!({
                "target_environment": s.environment,
                "required_approvals": 1,
                "approvers": null,
            }),
        ),
        (
            "switched-off",
            false,
            serde_json::json!({
                "target_environment": s.environment,
                "required_approvals": 1,
                "approvers": [outsider],
            }),
        ),
    ] {
        sqlx::query!(
            r#"INSERT INTO policies (project_id, name, policy_type, config, enabled)
               VALUES ($1, $2, 'approval', $3, $4)"#,
            s.project_id,
            name,
            config,
            enabled,
        )
        .execute(&s.f.db)
        .await?;
    }
    let deploy = Uuid::now_v7();
    sqlx::query!(
        r#"INSERT INTO release_intents
               (id, artifact, annotation_id, project_id, status, stages, stage_states)
           VALUES ($1, $2, $3, $4, 'ACTIVE', $5, $6)"#,
        deploy,
        Uuid::now_v7(),
        Uuid::now_v7(),
        s.project_id,
        serde_json::json!({
            "deploy": { "type": "deploy", "environment": s.environment, "depends_on": [] }
        }),
        serde_json::json!({ "deploy": { "status": "PENDING" } }),
    )
    .execute(&s.f.db)
    .await?;
    s.evaluate(deploy).await;
    assert_eq!(
        approvers_of(format!("{deploy}/policy/{}", s.environment), s.f.db.clone()).await,
        ids(vec![member, admin], s.f.db.clone()).await
    );

    s.cleanup().await;
    other.cleanup().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn plan_waits_for_outstanding_plan() -> anyhow::Result<()> {
    use anyhow::Context;

    a_burst_plan_waits_until_the_earlier_release_applies()
        .await
        .context("a burst plan waits until the earlier release applies")?;

    a_held_plan_is_not_superseded_by_the_deploy_it_waits_for()
        .await
        .context("a held plan is not superseded by the deploy it waits for")?;

    an_earlier_plan_in_flight_holds_a_later_one()
        .await
        .context("an earlier plan in flight holds a later one")?;

    a_plan_older_than_the_prune_age_does_not_block()
        .await
        .context("a plan older than the prune age does not block")?;

    a_rejected_plan_does_not_hold_up_the_next_one()
        .await
        .context("a rejected plan does not hold up the next one")?;

    a_deploy_release_never_waits()
        .await
        .context("a deploy release never waits")?;

    a_destination_that_saves_no_plans_never_waits()
        .await
        .context("a destination that saves no plans never waits")?;

    parked_no_op_plans_never_hold_a_new_plan()
        .await
        .context("parked no-op plans never hold a new plan")?;

    an_approved_no_op_plan_does_not_hold()
        .await
        .context("an approved no-op plan does not hold")?;

    a_plan_saved_before_changes_were_recorded_still_holds()
        .await
        .context("a plan saved before changes were recorded still holds")?;

    an_unapproved_older_plan_is_marked_stale_without_a_policy()
        .await
        .context("an unapproved older plan is marked stale without a policy")?;

    an_unapproved_older_plan_is_superseded_under_the_policy()
        .await
        .context("an unapproved older plan is superseded under the policy")?;

    a_same_branch_policy_only_marks_another_branch_stale()
        .await
        .context("a same-branch policy only marks another branch stale")?;

    the_wait_names_the_release_holding_the_destination()
        .await
        .context("the wait names the release holding the destination")?;

    a_parked_plan_is_an_approval_until_it_goes_stale()
        .await
        .context("a parked plan is an approval until it goes stale")?;

    an_approval_names_who_approved_it()
        .await
        .context("an approval names who approved it")?;

    an_auto_approved_plan_records_no_approval()
        .await
        .context("an auto-approved plan records no approval")?;

    a_parked_plan_superseded_under_the_policy_closes_as_superseded()
        .await
        .context("a parked plan superseded under the policy closes as superseded")?;

    replaying_an_approval_neither_moves_it_back_nor_announces()
        .await
        .context("replaying an approval neither moves it back nor announces")?;

    approving_and_rejecting_record_who_decided()
        .await
        .context("approving and rejecting record who decided")?;

    a_refused_approval_records_nothing()
        .await
        .context("a refused approval records nothing")?;

    a_deploy_waiting_on_an_approval_policy_is_an_approval_until_approved()
        .await
        .context("a deploy waiting on an approval policy is an approval until approved")?;

    a_rejection_leaves_a_policy_wait_open_and_disabling_the_policy_waives_it()
        .await
        .context("a rejection leaves a policy wait open and disabling the policy waives it")?;

    members_read_their_organisations_approvals_and_no_one_elses()
        .await
        .context("members read their organisation's approvals and no one else's")?;

    a_wait_tells_the_approvers_its_stage_or_policy_names()
        .await
        .context("a wait tells the approvers its stage or policy names")?;

    Ok(())
}
