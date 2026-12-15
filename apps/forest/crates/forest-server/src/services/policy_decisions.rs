use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Instant;

use anyhow::Context;
use chrono::Utc;
use forest_persistence::repositories::policy_scripts::{PgPolicyScripts, PolicyScripts};
use forest_policy::{
    CompiledPolicy, Decision, Limits, ReleaseContext, StageInfo, StageKind, combine,
};
use mire::{Command, EventStore, EventStoreError};
use sqlx::PgPool;
use uuid::Uuid;

use crate::destinations::terraform_plans::TerraformPlanStore;
use crate::destinations::terraformv1::saved_plans_digest;
use crate::domains::policy_decision::{
    self, Decide, PolicyDecision, PolicyDecisionEvent, PolicyMode, PolicyOutcome,
};
use crate::services::release_policy::ReleasePolicies;

const DELETED_DESTINATION: &str = "(deleted destination)";

#[derive(Debug, Clone)]
pub struct StageToDecide {
    pub intent_id: Uuid,
    pub stage_id: String,
    pub policies: Vec<String>,
    pub site: Site,
}

#[derive(Debug, Clone)]
pub enum Site {
    /// A plan stage's approval gate, judging its own saved plans.
    Approval { environment: String, destroy: bool },
    /// A pipeline policy stage. It judges the plans of `plan_stage`, the most
    /// recent plan stage before it, or no plan when there is none.
    Stage {
        routes: Vec<String>,
        default_route: Option<String>,
        plan_stage: Option<PlanStage>,
    },
}

#[derive(Debug, Clone)]
pub struct PlanStage {
    pub stage_id: String,
    pub environment: String,
}

impl StageToDecide {
    /// The route the stage takes on this decision: the policies' route,
    /// default_route on approve, none for require_human or deny.
    fn stage_route(&self, decision: &Decision) -> Option<String> {
        let Site::Stage { default_route, .. } = &self.site else {
            return None;
        };
        match &decision.outcome {
            forest_policy::Outcome::Route(route) => Some(route.clone()),
            forest_policy::Outcome::Approve => default_route.clone(),
            forest_policy::Outcome::RequireHuman | forest_policy::Outcome::Deny => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Decided {
    Already,
    /// Every saved plan of the stage is gone (applied or pruned), so nothing
    /// left can be judged fairly. Nothing is recorded.
    NothingToJudge,
    Recorded(Decision),
}

#[derive(Clone)]
pub struct PolicyDecisions {
    db: PgPool,
    events: EventStore,
}

struct Facts {
    organisation: String,
    project: String,
    branch: Option<String>,
    commit: Option<String>,
    source_type: Option<String>,
    annotator: Option<String>,
}

struct StageRelease {
    release_id: Uuid,
    destination_id: Uuid,
    destination: String,
}

struct LoadedPolicy {
    name: String,
    loaded: Result<(Arc<CompiledPolicy>, u32), String>,
}

impl PolicyDecisions {
    pub fn new(db: PgPool, events: EventStore) -> Self {
        Self { db, events }
    }

    pub async fn decision(
        &self,
        intent_id: Uuid,
        stage_id: &str,
    ) -> anyhow::Result<PolicyDecision> {
        Ok(self
            .events
            .load_or_default::<PolicyDecision>(&policy_decision::stream_id(intent_id, stage_id))
            .await?
            .state)
    }

    /// Shadow only: the result is recorded and returned, and nothing acts on
    /// it. A stage that already has a decision is not evaluated again.
    pub async fn decide_once(&self, stage: &StageToDecide) -> anyhow::Result<Decided> {
        let stream = policy_decision::stream_id(stage.intent_id, &stage.stage_id);
        let mut root = self
            .events
            .load_or_default::<PolicyDecision>(&stream)
            .await?;
        if root.state.decided.is_some() {
            return Ok(Decided::Already);
        }

        let Some((evaluations, decision)) = self.evaluate(stage).await? else {
            return Ok(Decided::NothingToJudge);
        };
        let (outcome, route) = PolicyOutcome::split(&decision.outcome);
        let mut events = evaluations;
        events.push(PolicyDecisionEvent::PolicyDecided {
            intent_id: stage.intent_id,
            stage_id: stage.stage_id.clone(),
            outcome,
            route,
            reason: decision.reason.clone(),
            mode: PolicyMode::Shadow,
            enforced: false,
            stage_route: stage.stage_route(&decision),
            at: Utc::now(),
        });

        let events = match (Decide { events }).handle(&root.state) {
            Ok(events) => events,
            Err(never) => match never {},
        };
        root.record_many(events);
        let mut scope = self.events.begin_transaction().await?;
        match scope.save(&mut root).await {
            Ok(_) => {}
            Err(EventStoreError::ConcurrencyConflict { .. }) => return Ok(Decided::Already),
            Err(e) => return Err(e.into()),
        }
        scope.commit().await?;
        Ok(Decided::Recorded(decision))
    }

    async fn evaluate(
        &self,
        stage: &StageToDecide,
    ) -> anyhow::Result<Option<(Vec<PolicyDecisionEvent>, Decision)>> {
        let inputs = match &stage.site {
            Site::Approval {
                environment,
                destroy,
            } => {
                if *destroy {
                    return Ok(Some((
                        vec![],
                        Decision::require_human(
                            "a destroy plan is approved by a person, never a policy",
                        ),
                    )));
                }
                match self.approval_inputs(stage, environment).await? {
                    Some(inputs) => inputs,
                    None => return Ok(None),
                }
            }
            Site::Stage {
                routes, plan_stage, ..
            } => {
                self.stage_inputs(stage, routes, plan_stage.as_ref())
                    .await?
            }
        };
        let policies = self
            .load_policies(&inputs.organisation, &stage.policies)
            .await?;
        let inputs = inputs.inputs;

        let stage = stage.clone();
        match tokio::task::spawn_blocking(move || judge(&stage, &inputs, &policies)).await {
            Ok(judged) => Ok(Some(judged)),
            Err(e) if e.is_panic() => {
                tracing::error!(kind = "policy_evaluation_panicked", "policies panicked");
                Ok(Some((
                    vec![],
                    Decision::require_human("evaluating the policies failed (panic)"),
                )))
            }
            Err(e) => Err(anyhow::Error::new(e).context("run the policies")),
        }
    }

    /// One input per destination release, each with the reduced plan
    /// recorded for the saved plan that would be applied. None when every
    /// saved plan is gone.
    async fn approval_inputs(
        &self,
        stage: &StageToDecide,
        environment: &str,
    ) -> anyhow::Result<Option<Inputs>> {
        let facts = self.facts(stage.intent_id).await?;
        let releases = self
            .stage_releases(stage.intent_id, &stage.stage_id)
            .await?;
        let plans = TerraformPlanStore::new(self.db.clone());
        let reduced = ReleasePolicies::new(self.events.clone());

        let mut inputs = Vec::with_capacity(releases.len());
        let mut any_saved = false;
        for release in releases {
            let saved = plans
                .load(stage.intent_id, release.destination_id)
                .await
                .context("load the saved plan for the approval policies")?;
            any_saved |= !saved.is_empty();
            let (plan, fault) = read_plan(
                reduced
                    .plan(release.release_id, &saved_plans_digest(&saved))
                    .await,
            )?;
            inputs.push(Input {
                context: facts.context(
                    environment,
                    vec![release.destination.clone()],
                    plan,
                    stage,
                    StageKind::Approval,
                    vec![],
                ),
                release_id: Some(release.release_id),
                destination: release.destination,
                fault,
            });
        }
        if !any_saved {
            return Ok(None);
        }
        Ok(Some(Inputs {
            organisation: facts.organisation,
            inputs,
        }))
    }

    /// One input per release of the plan stage before the policy stage, with
    /// the latest plan recorded for it, or a single input without a plan. A
    /// plan stage whose plan is unavailable is a fault, not "no plan stage",
    /// so a script never mistakes one for the other.
    async fn stage_inputs(
        &self,
        stage: &StageToDecide,
        routes: &[String],
        plan_stage: Option<&PlanStage>,
    ) -> anyhow::Result<Inputs> {
        let facts = self.facts(stage.intent_id).await?;
        let mut inputs = Vec::new();
        if let Some(plan_stage) = plan_stage {
            let reduced = ReleasePolicies::new(self.events.clone());
            for release in self
                .stage_releases(stage.intent_id, &plan_stage.stage_id)
                .await?
            {
                let (plan, fault) = match read_plan(reduced.latest_plan(release.release_id).await)?
                {
                    (None, None) => (
                        None,
                        Some(format!(
                            "plan stage '{}' has no readable plan for {} (not recorded, or it \
                             could not be reduced)",
                            plan_stage.stage_id, release.destination
                        )),
                    ),
                    read => read,
                };
                inputs.push(Input {
                    context: facts.context(
                        &plan_stage.environment,
                        vec![release.destination.clone()],
                        plan,
                        stage,
                        StageKind::Stage,
                        routes.to_vec(),
                    ),
                    release_id: Some(release.release_id),
                    destination: release.destination,
                    fault,
                });
            }
        }
        if inputs.is_empty() {
            inputs.push(Input {
                context: facts.context(
                    plan_stage.map_or("", |p| p.environment.as_str()),
                    vec![],
                    None,
                    stage,
                    StageKind::Stage,
                    routes.to_vec(),
                ),
                release_id: None,
                destination: String::new(),
                fault: None,
            });
        }
        Ok(Inputs {
            organisation: facts.organisation,
            inputs,
        })
    }

    /// Fails only on an infrastructure error, which a later sweep retries. A
    /// policy that is missing, retired or does not compile is an outcome.
    async fn load_policies(
        &self,
        organisation: &str,
        names: &[String],
    ) -> anyhow::Result<Vec<LoadedPolicy>> {
        let scripts = PolicyScripts::new(PgPolicyScripts::new(self.db.clone()));
        let mut loaded = Vec::new();
        for name in names {
            let record = scripts
                .get(organisation, name)
                .await
                .with_context(|| format!("load policy `{name}`"))?;
            let result = match record {
                None => Err(format!("policy `{name}` does not exist")),
                Some(record) if record.status != "active" => {
                    Err(format!("policy `{name}` is retired"))
                }
                Some(record) => match cached(name, &record.hash) {
                    Some(compiled) => Ok((compiled, record.version)),
                    None => {
                        match scripts
                            .version(organisation, name, record.version)
                            .await
                            .with_context(|| format!("load policy `{name}`"))?
                        {
                            None => Err(format!(
                                "policy `{name}` has no version {} (missing_version)",
                                record.version
                            )),
                            Some(version) => {
                                forest_policy::compile(name, &version.script, &Limits::default())
                                    .map(|compiled| (remember(compiled), version.version))
                                    .map_err(|e| e.to_string())
                            }
                        }
                    }
                },
            };
            if let Err(reason) = &result {
                tracing::warn!(
                    organisation,
                    policy = name,
                    kind = "policy_unavailable",
                    "{reason}"
                );
            }
            loaded.push(LoadedPolicy {
                name: name.clone(),
                loaded: result,
            });
        }
        Ok(loaded)
    }

    async fn facts(&self, intent_id: Uuid) -> anyhow::Result<Facts> {
        let row = sqlx::query!(
            r#"SELECT p.organisation, p.project,
                      a.ref->>'commit_branch' AS "branch?",
                      a.ref->>'commit_sha' AS "commit?",
                      a.source->>'source_type' AS "source_type?",
                      COALESCE(a.source->>'username', a.source->>'email') AS "annotator?"
               FROM release_intents ri
               JOIN projects p ON p.id = ri.project_id
               LEFT JOIN annotations a ON a.id = ri.annotation_id
               WHERE ri.id = $1"#,
            intent_id,
        )
        .fetch_one(&self.db)
        .await
        .context("load the release's facts for its policies")?;
        Ok(Facts {
            organisation: row.organisation,
            project: row.project,
            branch: row.branch,
            commit: row.commit,
            source_type: row.source_type,
            annotator: row.annotator,
        })
    }

    async fn stage_releases(
        &self,
        intent_id: Uuid,
        stage_id: &str,
    ) -> anyhow::Result<Vec<StageRelease>> {
        let rows = sqlx::query!(
            r#"SELECT rs.release_id, rs.destination_id, d.name AS "destination?"
               FROM release_states rs
               LEFT JOIN destinations d ON d.id = rs.destination_id
               WHERE rs.release_intent_id = $1 AND rs.stage_id = $2
               ORDER BY rs.release_id"#,
            intent_id,
            stage_id,
        )
        .fetch_all(&self.db)
        .await
        .context("load the stage's releases for its policies")?;
        Ok(rows
            .into_iter()
            .map(|r| StageRelease {
                release_id: r.release_id,
                destination_id: r.destination_id,
                destination: r
                    .destination
                    .unwrap_or_else(|| DELETED_DESTINATION.to_string()),
            })
            .collect())
    }
}

struct Inputs {
    organisation: String,
    inputs: Vec<Input>,
}

struct Input {
    release_id: Option<Uuid>,
    destination: String,
    context: ReleaseContext,
    fault: Option<String>,
}

impl Facts {
    fn context(
        &self,
        environment: &str,
        destinations: Vec<String>,
        plan: Option<forest_policy::Plan>,
        stage: &StageToDecide,
        kind: StageKind,
        routes: Vec<String>,
    ) -> ReleaseContext {
        ReleaseContext {
            organisation: self.organisation.clone(),
            project: self.project.clone(),
            environment: environment.to_string(),
            destinations,
            branch: self.branch.clone(),
            commit: self.commit.clone(),
            source_type: self.source_type.clone(),
            annotator: self.annotator.clone(),
            images: vec![],
            plan,
            stage: StageInfo {
                id: stage.stage_id.clone(),
                kind,
            },
            routes,
        }
    }
}

/// A plan that cannot be read for a reason retrying will not fix is a
/// recorded fault; anything else is an error a later pass retries.
fn read_plan(
    loaded: anyhow::Result<Option<forest_policy::Plan>>,
) -> anyhow::Result<(Option<forest_policy::Plan>, Option<String>)> {
    match loaded {
        Ok(plan) => Ok((plan, None)),
        Err(e) => match permanent_fault(&e) {
            Some(kind) => Ok((
                None,
                Some(format!("the recorded plan is unreadable ({kind})")),
            )),
            None => Err(e.context("load the recorded plan for the policies")),
        },
    }
}

/// A fault that retrying cannot fix: it becomes a recorded require_human
/// instead of a retry every pass.
fn permanent_fault(e: &anyhow::Error) -> Option<&'static str> {
    match e.downcast_ref::<EventStoreError>() {
        Some(EventStoreError::Deserialization { .. }) => Some("undecodable_stream"),
        Some(EventStoreError::StreamCorruption { .. }) => Some("corrupt_stream"),
        _ => None,
    }
}

fn judge(
    stage: &StageToDecide,
    inputs: &[Input],
    policies: &[LoadedPolicy],
) -> (Vec<PolicyDecisionEvent>, Decision) {
    let limits = Limits::default();
    let mut events = Vec::new();
    let mut per_release = Vec::new();
    for Input {
        release_id,
        destination,
        context,
        fault,
    } in inputs
    {
        let input_digest = context.input_digest();
        let mut decisions = Vec::new();
        for policy in policies {
            let started = Instant::now();
            let (version, hash, decision, error, log) = match (&policy.loaded, fault) {
                (_, Some(reason)) => (
                    None,
                    None,
                    Decision::require_human(reason.clone()),
                    Some(reason.clone()),
                    vec![],
                ),
                (Err(reason), None) => (
                    None,
                    None,
                    Decision::require_human(reason.clone()),
                    Some(reason.clone()),
                    vec![],
                ),
                (Ok((compiled, version)), None) => {
                    let evaluation = forest_policy::evaluate(compiled, context, &limits);
                    (
                        Some(*version),
                        Some(compiled.hash.clone()),
                        evaluation.decision,
                        evaluation.error,
                        evaluation.log,
                    )
                }
            };
            let (outcome, route) = PolicyOutcome::split(&decision.outcome);
            events.push(PolicyDecisionEvent::PolicyEvaluated {
                intent_id: stage.intent_id,
                stage_id: stage.stage_id.clone(),
                release_id: *release_id,
                destination: destination.clone(),
                policy: policy.name.clone(),
                version,
                hash,
                input_digest: input_digest.clone(),
                outcome,
                route,
                reason: decision.reason.clone(),
                error,
                log,
                mode: PolicyMode::Shadow,
                enforced: false,
                duration_ms: started.elapsed().as_millis() as u64,
                at: Utc::now(),
            });
            decisions.push(decision);
        }
        per_release.push(combine(&decisions));
    }
    (events, combine(&per_release))
}

const COMPILED_CACHE_LIMIT: usize = 256;

static COMPILED: LazyLock<Mutex<HashMap<String, Arc<CompiledPolicy>>>> =
    LazyLock::new(Default::default);

/// Keyed by name as well: the compiled policy's name appears in its errors.
fn cached(name: &str, hash: &str) -> Option<Arc<CompiledPolicy>> {
    COMPILED.lock().ok()?.get(&cache_key(name, hash)).cloned()
}

fn cache_key(name: &str, hash: &str) -> String {
    format!("{name}\0{hash}")
}

fn remember(compiled: CompiledPolicy) -> Arc<CompiledPolicy> {
    let compiled = Arc::new(compiled);
    if let Ok(mut cache) = COMPILED.lock() {
        if cache.len() >= COMPILED_CACHE_LIMIT {
            cache.clear();
        }
        cache.insert(cache_key(&compiled.name, &compiled.hash), compiled.clone());
    }
    compiled
}

pub trait PolicyDecisionsState {
    fn policy_decisions(&self) -> PolicyDecisions;
}

impl PolicyDecisionsState for crate::State {
    fn policy_decisions(&self) -> PolicyDecisions {
        PolicyDecisions::new(self.db.clone(), self.event_store.clone())
    }
}
