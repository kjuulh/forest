use std::collections::BTreeMap;
use std::io::IsTerminal;

use anyhow::Context;
use forest_release_intents_proto::forest::v1 as wire;
use serde::Serialize;
use uuid::Uuid;

use crate::{
    cli::output::OutputFormat,
    grpc::{
        GrpcClientState,
        release_watch::{ReleaseProgress, WatchEnd, WatchMode},
    },
    models::{project::Project, release_annotation::ReleaseAnnotation},
    state::State,
};

/// List attempts for a release slug, or show one intent's stages, destinations,
/// plan output and deploy logs.
///
/// By default a snapshot: it prints what has been persisted and exits, also
/// for a release still in flight or parked awaiting approval. For a parked
/// plan stage it ends with the command that approves it, so read the plan and
/// then run that line. `--follow` streams until the release is terminal.
#[derive(clap::Parser)]
pub struct ShowCommand {
    /// Release slug, release-intent UUID, or the start of one (at least 8
    /// characters, as `forest project releases` prints). Omit for an
    /// interactive picker, or a list of recent releases without a terminal.
    #[arg()]
    target: Option<String>,

    #[arg(long, short = 'o')]
    organisation: Option<String>,

    #[arg(long, short = 'p')]
    project: Option<String>,

    /// Limit rendering to a single stage by id.
    #[arg(long)]
    stage: Option<String>,

    /// Skip header/stage/destination sections; print only plan output
    /// and deploy log blocks. Useful for `... --logs-only > release.log`.
    #[arg(long)]
    logs_only: bool,

    /// Keep streaming until the release is terminal instead of exiting once
    /// the persisted history is printed. On a release parked awaiting approval
    /// this waits until someone approves or rejects it.
    #[arg(long)]
    follow: bool,

    /// Wait for the read model to include a committed change for this full intent UUID.
    #[arg(long, requires = "target", conflicts_with_all = ["follow", "page_size", "page_token"])]
    watch: bool,

    /// Wait for this specific write receipt instead of the current committed change.
    #[arg(long, requires = "watch")]
    receipt: Option<String>,

    /// Number of attempts to list (default 50 for a slug, 20 without a target).
    #[arg(long, value_parser = clap::value_parser!(u8).range(1..=100))]
    page_size: Option<u8>,

    /// Continue a previous list with the same target and scope.
    #[arg(long)]
    page_token: Option<String>,
}

impl ShowCommand {
    pub async fn execute(&self, state: &State) -> anyhow::Result<()> {
        let grpc = state.grpc_client();

        let target = self.target.as_deref();
        let org = self.organisation.as_deref();
        let project = self.project.as_deref();
        let detail = self.follow || self.logs_only || self.stage.is_some();
        let lookup = target.and_then(IntentLookup::parse);
        anyhow::ensure!(
            !self.watch || matches!(lookup, Some(IntentLookup::Exact(_))),
            "--watch requires a full release intent UUID"
        );
        let page_token = self.page_token.as_deref().unwrap_or_default();
        if !detail
            && lookup.is_none()
            && (target.is_some()
                || !std::io::stdin().is_terminal()
                || self.page_size.is_some()
                || !page_token.is_empty())
        {
            let organisation = if target.is_none() {
                Some(organisation(state, org).await?)
            } else {
                org.map(str::to_owned)
            };
            return super::attempts::show_list(
                state,
                organisation.as_deref(),
                project,
                target,
                self.page_size
                    .unwrap_or(if target.is_some() { 50 } else { 20 }),
                page_token,
            )
            .await;
        }
        anyhow::ensure!(
            self.page_size.is_none() && self.page_token.is_none(),
            "paging options are only available when listing attempts"
        );
        let resolved = match (target, lookup) {
            (_, Some(lookup)) => {
                let organisation = organisation(state, org).await?;
                if self.watch
                    && let IntentLookup::Exact(id) = &lookup
                {
                    grpc.wait_for_release_projection(wire::WatchReleaseIntentRequest {
                        organisation: organisation.clone(),
                        project: project.map(str::to_owned),
                        id: id.clone(),
                        projection_receipt: self.receipt.clone(),
                        ..Default::default()
                    })
                    .await?;
                }
                // A separate read may reach a different replica or a new generation.
                // Do not display a snapshot older than the confirmed receipt.
                resolve_intent(
                    state,
                    lookup,
                    &organisation,
                    project,
                    self.follow || self.watch,
                )
                .await?
            }
            (Some(slug), None) => {
                resolve_slug_pick(state, org, project, slug, true, self.follow).await?
            }
            (None, None) if !std::io::stdin().is_terminal() => {
                anyhow::bail!(
                    "--follow, --logs-only and --stage need a release: pass its full intent UUID"
                )
            }
            (None, None) => pick_release_interactive(state, org, project, self.follow).await?,
        };

        let ResolvedRelease {
            annotation,
            project,
            intent_id,
            mut intent_state,
        } = resolved;

        let stages_filter: Option<&str> = self.stage.as_deref();

        let signals = match grpc.list_signals(intent_id).await {
            Ok(signals) => signals,
            Err(e) => {
                tracing::warn!("could not fetch release signals: {e:#}");
                Vec::new()
            }
        };

        let mut output = ShowOutput::new(&annotation, &project, &intent_id, &intent_state);
        output.verbose = state.config.verbose > 0;

        let format = state.config.format;
        let json_mode = matches!(format, OutputFormat::Json);

        if !json_mode && !self.logs_only {
            print!("{}", output.render_header());
        }

        let mode = if self.follow {
            WatchMode::Follow
        } else {
            WatchMode::Snapshot
        };
        let depends_on = intent_state
            .stages
            .iter()
            .map(|s| (s.stage_id.clone(), s.depends_on.clone()))
            .collect();
        let mut log_buffers: BTreeMap<String, Vec<DestLog>> = BTreeMap::new();
        let mut announced_parked = false;
        let mut any_stage_failed = intent_state
            .stages
            .iter()
            .any(|s| matches!(stage_status_name(s.status), "FAILED" | "CANCELLED"));

        let watch = grpc
            .watch_release(
                intent_id,
                mode,
                ReleaseProgress::with_dependencies(depends_on),
                |event, progress| {
                    use forest_grpc_interface::wait_release_event::Event;
                    if let Some(Event::StageUpdate(stage)) = &event.event {
                        any_stage_failed |= matches!(stage.status.as_str(), "FAILED" | "CANCELLED");
                    }
                    if let Some(Event::LogLine(line)) = &event.event {
                        let stderr = matches!(
                            forest_grpc_interface::LogChannel::try_from(line.channel),
                            Ok(forest_grpc_interface::LogChannel::Stderr)
                        );
                        log_buffers
                            .entry(line.destination.clone())
                            .or_default()
                            .push(DestLog {
                                line: line.line.clone(),
                                timestamp: line.timestamp.clone(),
                                stderr,
                            });
                    }
                    if mode == WatchMode::Follow && !announced_parked && progress.is_parked() {
                        announced_parked = true;
                        eprintln!(
                            "awaiting approval: {}; --follow waits until it is approved or rejected",
                            progress.awaiting_approval().join(", ")
                        );
                    }
                },
            )
            .await
            .map_err(|e| {
                tracing::warn!("wait_release stream error: {e:#}");
                e
            });
        let watch = if mode == WatchMode::Follow {
            let watch = watch.context("follow release stream")?;
            if !watch.progress.is_terminal() {
                anyhow::bail!("release stream ended before a terminal release outcome");
            }
            Some(watch)
        } else {
            watch.ok()
        };

        if mode == WatchMode::Follow && watch.as_ref().is_some_and(|w| w.end == WatchEnd::Terminal)
        {
            intent_state = resolve_intent(
                state,
                IntentLookup::Exact(intent_id.to_string()),
                &project.organisation,
                Some(&project.project),
                true,
            )
            .await
            .context("refresh followed release state")?
            .intent_state;
            any_stage_failed |= intent_state
                .stages
                .iter()
                .any(|s| matches!(stage_status_name(s.status), "FAILED" | "CANCELLED"));
        }
        let mut plan_outputs: BTreeMap<String, forest_grpc_interface::GetPlanOutputResponse> =
            BTreeMap::new();
        for stage in intent_state
            .stages
            .iter()
            .filter(|s| stages_filter.map(|sf| s.stage_id == sf).unwrap_or(true))
        {
            if !is_plan_stage(stage.stage_type) && !is_policy_stage(stage.stage_type) {
                continue;
            }
            match grpc.get_plan_output(intent_id, &stage.stage_id).await {
                Ok(plan) => {
                    plan_outputs.insert(stage.stage_id.clone(), plan);
                }
                Err(e) => {
                    tracing::warn!(stage = %stage.stage_id, "could not fetch plan output: {e:#}");
                }
            }
        }
        output.attach_state(&intent_state, &plan_outputs, stages_filter);
        output.attach_signals(&signals);

        let parked: Vec<String> = match &watch {
            Some(w) => w.progress.awaiting_approval(),
            None => intent_state
                .stages
                .iter()
                .filter(|s| s.approval_status.as_deref() == Some("AWAITING_APPROVAL"))
                .map(|s| s.stage_id.clone())
                .collect(),
        };
        let awaiting: Vec<String> = parked
            .iter()
            .cloned()
            .filter(|id| {
                !intent_state
                    .stages
                    .iter()
                    .any(|s| &s.stage_id == id && is_stale(s.error_message.as_deref()))
            })
            .collect();
        let in_progress = watch.as_ref().is_some_and(|w| {
            w.end == WatchEnd::Snapshot && !w.progress.is_terminal() && parked.is_empty()
        });

        if stages_filter.is_some() {
            log_buffers
                .retain(|dest, _| output.destinations.iter().any(|d| d.destination == *dest));
        }

        output.attach_logs(&log_buffers);
        output.awaiting_approval = awaiting.clone();
        output.in_progress = in_progress;

        let command_target = format!("{intent_id} --organisation {}", project.organisation);
        let hints: Vec<String> = awaiting
            .iter()
            .map(|stage| super::approval_hint(stage, &command_target))
            .collect();

        if json_mode {
            let json = serde_json::to_string_pretty(&output).context("serialize show output")?;
            println!("{json}");
        } else if self.logs_only {
            render_logs_only(&output.plan_outputs, &log_buffers);
            for hint in &hints {
                eprintln!("{hint}");
            }
        } else {
            print!("{}", output.render_body(&log_buffers));
            for hint in &hints {
                println!("{hint}");
            }
        }

        if in_progress && !json_mode {
            eprintln!(
                "release is still in progress; follow it with: forest release show {command_target} --follow"
            );
        }

        let any_failed = match &watch {
            Some(w) => w.result.any_failed(),
            None => intent_state
                .steps
                .iter()
                .any(|s| matches!(s.status.as_str(), "FAILED" | "TIMED_OUT" | "CANCELLED")),
        };

        if any_failed || any_stage_failed {
            anyhow::bail!("release reached a non-success terminal state");
        }

        Ok(())
    }
}

pub(crate) struct ResolvedRelease {
    pub(crate) annotation: ReleaseAnnotation,
    pub(crate) project: Project,
    pub(crate) intent_id: Uuid,
    pub(crate) intent_state: forest_grpc_interface::ReleaseIntentState,
}

pub(crate) async fn resolve_target(
    state: &State,
    target: &str,
    organisation_hint: Option<&str>,
    project_hint: Option<&str>,
) -> anyhow::Result<ResolvedRelease> {
    let lookup = IntentLookup::parse(target);
    if matches!(lookup, Some(IntentLookup::Exact(_))) {
        let organisation = organisation(state, organisation_hint).await?;
        return resolve_intent(state, lookup.unwrap(), &organisation, project_hint, true).await;
    }
    anyhow::ensure!(
        std::io::stdin().is_terminal(),
        "pass the full release intent UUID when not using an interactive terminal"
    );
    if let Some(lookup) = lookup {
        let organisation = organisation(state, organisation_hint).await?;
        let picked = resolve_intent(state, lookup, &organisation, project_hint, true).await?;
        anyhow::ensure!(
            inquire::Confirm::new(&format!("Select release attempt {}?", picked.intent_id))
                .with_default(false)
                .prompt()?,
            "no release attempt selected"
        );
        return resolve_intent(
            state,
            IntentLookup::Exact(picked.intent_id.to_string()),
            &organisation,
            Some(&picked.project.project),
            true,
        )
        .await;
    }
    resolve_slug_pick(state, organisation_hint, project_hint, target, false, true).await
}

async fn resolve_slug_pick(
    state: &State,
    organisation: Option<&str>,
    project: Option<&str>,
    slug: &str,
    auto_select_unique: bool,
    strong: bool,
) -> anyhow::Result<ResolvedRelease> {
    let (id, organisation, project) =
        super::attempts::pick(state, organisation, project, Some(slug), auto_select_unique).await?;
    resolve_intent(
        state,
        IntentLookup::Exact(id.to_string()),
        &organisation,
        Some(&project),
        strong,
    )
    .await
}

pub(crate) async fn pick_release_interactive(
    state: &State,
    organisation_hint: Option<&str>,
    project_hint: Option<&str>,
    strong: bool,
) -> anyhow::Result<ResolvedRelease> {
    anyhow::ensure!(
        std::io::stdin().is_terminal(),
        "pass the full release intent UUID when not using an interactive terminal"
    );
    let organisation = organisation(state, organisation_hint).await?;
    let (id, organisation, project) =
        super::attempts::pick(state, Some(&organisation), project_hint, None, false).await?;
    resolve_intent(
        state,
        IntentLookup::Exact(id.to_string()),
        &organisation,
        Some(&project),
        strong,
    )
    .await
}

async fn resolve_intent(
    state: &State,
    lookup: IntentLookup,
    organisation: &str,
    project: Option<&str>,
    strong: bool,
) -> anyhow::Result<ResolvedRelease> {
    use wire::get_release_intent_request::Identifier;
    let grpc = state.grpc_client();
    let identifier = match &lookup {
        IntentLookup::Exact(id) => Identifier::Id(id.clone()),
        IntentLookup::Prefix(prefix) => Identifier::IdPrefix(prefix.clone()),
    };
    if let Some(response) = grpc
        .get_release_intent(wire::GetReleaseIntentRequest {
            organisation: organisation.into(),
            project: project.map(str::to_owned),
            identifier: Some(identifier),
            strong,
            ..Default::default()
        })
        .await?
    {
        let intent = response
            .intent
            .into_option()
            .context("missing release intent")?;
        let project = intent
            .project
            .into_option()
            .context("missing release project")?;
        let created = intent
            .created_at
            .into_option()
            .context("missing release creation time")?;
        let created_at =
            chrono::DateTime::from_timestamp(created.seconds, created.nanos.try_into()?)
                .context("invalid release creation time")?
                .to_rfc3339();
        let annotation = response
            .annotation
            .into_option()
            .context("release annotation not found")?;
        let annotation =
            decode_shared::<_, forest_grpc_interface::Artifact>(annotation)?.try_into()?;
        let intent_id = intent.id.parse()?;
        return Ok(ResolvedRelease {
            annotation,
            project: Project {
                organisation: project.organisation,
                project: project.project.clone(),
            },
            intent_id,
            intent_state: forest_grpc_interface::ReleaseIntentState {
                release_intent_id: intent.id,
                artifact_id: intent.artifact_id,
                project: project.project,
                created_at,
                stages: response
                    .stages
                    .into_iter()
                    .map(decode_shared)
                    .collect::<Result<_, _>>()?,
                steps: response
                    .steps
                    .into_iter()
                    .map(decode_shared)
                    .collect::<Result<_, _>>()?,
                ..Default::default()
            },
        });
    }

    let states = grpc
        .get_release_intent_states(organisation, project, true)
        .await
        .context("get release intent states on the older server")?;
    if project.is_none()
        && states.release_intents.len() >= 50
        && matches!(lookup, IntentLookup::Prefix(_))
    {
        anyhow::bail!(
            "this older server cannot resolve prefixes outside its recent history; pass the full UUID or --project"
        );
    }
    let scope = project
        .map(|p| format!("{organisation}/{p}"))
        .unwrap_or_else(|| organisation.into());
    let intent_state = find_intent(states.release_intents, &lookup, &scope)?;
    let intent_id = intent_state.release_intent_id.parse()?;
    let artifact_id: Uuid = intent_state.artifact_id.parse()?;
    let annotation = grpc
        .get_release_annotations_by_project(organisation, &intent_state.project)
        .await
        .context("get release annotations on the older server")?
        .into_iter()
        .find(|a| a.artifact_id == artifact_id)
        .with_context(|| format!("no annotation found for artifact {artifact_id}"))?;
    Ok(ResolvedRelease {
        annotation,
        project: Project {
            organisation: organisation.into(),
            project: intent_state.project.clone(),
        },
        intent_id,
        intent_state,
    })
}

fn decode_shared<A: buffa::Message, B: prost::Message + Default>(value: A) -> anyhow::Result<B> {
    B::decode(value.encode_to_bytes()).context("decode release detail")
}

enum IntentLookup {
    Exact(String),
    Prefix(String),
}

impl IntentLookup {
    fn parse(target: &str) -> Option<Self> {
        if let Ok(id) = target.parse::<Uuid>() {
            Some(Self::Exact(id.to_string()))
        } else if is_intent_prefix(target) {
            Some(Self::Prefix(target.replace('-', "").to_ascii_lowercase()))
        } else {
            None
        }
    }
}

fn is_intent_prefix(target: &str) -> bool {
    target.len() >= 8
        && target.chars().all(|c| c.is_ascii_hexdigit() || c == '-')
        && (8..32).contains(&target.chars().filter(char::is_ascii_hexdigit).count())
}

fn find_intent(
    intents: Vec<forest_grpc_interface::ReleaseIntentState>,
    lookup: &IntentLookup,
    scope: &str,
) -> anyhow::Result<forest_grpc_interface::ReleaseIntentState> {
    let mut matches: Vec<_> = intents
        .into_iter()
        .filter(|i| match lookup {
            IntentLookup::Exact(id) => i.release_intent_id == *id,
            IntentLookup::Prefix(prefix) => i
                .release_intent_id
                .bytes()
                .filter(|b| *b != b'-')
                .take(prefix.len())
                .eq(prefix.bytes()),
        })
        .collect();
    match (matches.len(), lookup) {
        (1, _) => Ok(matches.remove(0)),
        (0, IntentLookup::Exact(id)) => anyhow::bail!("release-intent {id} not found in {scope}"),
        (0, IntentLookup::Prefix(prefix)) => {
            anyhow::bail!("no release intent in {scope} starts with '{prefix}'")
        }
        (_, IntentLookup::Exact(id)) => {
            anyhow::bail!("release-intent {id} matched more than once in {scope}")
        }
        (_, IntentLookup::Prefix(prefix)) => {
            let ids: Vec<_> = matches
                .iter()
                .map(|i| {
                    format!(
                        "  {} ({}, {})",
                        i.release_intent_id, i.project, i.created_at
                    )
                })
                .collect();
            anyhow::bail!(
                "'{prefix}' matches {} release intents in {scope}; give more characters:\n{}",
                matches.len(),
                ids.join("\n")
            )
        }
    }
}

#[derive(Serialize)]
struct ShowOutput {
    slug: String,
    release_intent_id: String,
    artifact_id: String,
    project: String,
    created_at: String,
    title: String,
    description: Option<String>,
    actor: ActorRef,
    source: SourceRef,
    stages: Vec<StageView>,
    destinations: Vec<DestView>,
    plan_outputs: Vec<PlanView>,
    logs: Vec<DestLogView>,
    awaiting_approval: Vec<String>,
    in_progress: bool,
    #[serde(skip)]
    verbose: bool,
}

#[derive(Serialize)]
struct ActorRef {
    user: Option<String>,
    email: Option<String>,
    source_type: Option<String>,
    run_url: Option<String>,
}

#[derive(Serialize)]
struct SourceRef {
    commit_sha: Option<String>,
    branch: Option<String>,
    repo_url: Option<String>,
    version: Option<String>,
}

#[derive(Serialize)]
struct StageView {
    stage_id: String,
    stage_type: String,
    status: String,
    started_at: Option<String>,
    completed_at: Option<String>,
    error_message: Option<String>,
    approval_status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    approval_reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    policy: Option<PolicyDecisionView>,
}

#[derive(Serialize, Clone)]
struct PolicyDecisionView {
    outcome: String,
    route: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    stage_route: Option<String>,
    reason: String,
    mode: String,
    enforced: bool,
    evaluations: Vec<PolicyEvaluationView>,
}

#[derive(Serialize, Clone)]
struct PolicyEvaluationView {
    destination: String,
    policy: String,
    version: Option<u32>,
    hash: Option<String>,
    outcome: String,
    reason: String,
    error: Option<String>,
    duration_ms: u64,
}

impl From<&forest_grpc_interface::ApprovalPolicyDecision> for PolicyDecisionView {
    fn from(d: &forest_grpc_interface::ApprovalPolicyDecision) -> Self {
        Self {
            outcome: d.outcome.clone(),
            route: d.route.clone(),
            stage_route: d.stage_route.clone(),
            reason: d.reason.clone(),
            mode: d.mode.clone(),
            enforced: d.enforced,
            evaluations: d
                .evaluations
                .iter()
                .map(|e| PolicyEvaluationView {
                    destination: e.destination_name.clone(),
                    policy: e.policy.clone(),
                    version: e.version,
                    hash: e.hash.clone(),
                    outcome: e.outcome.clone(),
                    reason: e.reason.clone(),
                    error: e.error.clone(),
                    duration_ms: e.duration_ms,
                })
                .collect(),
        }
    }
}

#[derive(Serialize)]
struct DestView {
    destination: String,
    environment: String,
    status: String,
    error_message: Option<String>,
    stage_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    attempt: Option<i32>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    interruptions: Vec<String>,
    signals: Vec<SignalView>,
}

#[derive(Serialize, Clone)]
struct SignalView {
    name: String,
    status: String,
    detail: String,
    observed_at: String,
    reported_by: String,
}

#[derive(Serialize)]
struct PlanView {
    stage_id: String,
    status: String,
    outputs: Vec<PlanDestView>,
}

#[derive(Serialize)]
struct PlanDestView {
    destination: String,
    status: String,
    plan_output: String,
}

#[derive(Serialize)]
struct DestLogView {
    destination: String,
    lines: Vec<LogLineView>,
}

#[derive(Serialize)]
struct LogLineView {
    line: String,
    timestamp: String,
    channel: &'static str,
}

struct DestLog {
    line: String,
    timestamp: String,
    stderr: bool,
}

impl ShowOutput {
    fn new(
        annotation: &ReleaseAnnotation,
        project: &Project,
        intent_id: &Uuid,
        intent_state: &forest_grpc_interface::ReleaseIntentState,
    ) -> Self {
        Self {
            slug: annotation.slug.clone(),
            release_intent_id: intent_id.to_string(),
            artifact_id: annotation.artifact_id.to_string(),
            project: format!("{}/{}", project.organisation, project.project),
            created_at: intent_state.created_at.clone(),
            title: annotation.context.title.clone(),
            description: annotation.context.description.clone(),
            actor: ActorRef {
                user: annotation.source.username.clone(),
                email: annotation.source.email.clone(),
                source_type: annotation.source.source_type.clone(),
                run_url: annotation.source.run_url.clone(),
            },
            source: SourceRef {
                commit_sha: annotation.reference.as_ref().map(|r| r.commit_sha.clone()),
                branch: annotation
                    .reference
                    .as_ref()
                    .and_then(|r| r.commit_branch.clone()),
                repo_url: annotation
                    .reference
                    .as_ref()
                    .and_then(|r| r.repo_url.clone()),
                version: annotation
                    .reference
                    .as_ref()
                    .and_then(|r| r.version.clone()),
            },
            stages: Vec::new(),
            destinations: Vec::new(),
            plan_outputs: Vec::new(),
            logs: Vec::new(),
            awaiting_approval: Vec::new(),
            in_progress: false,
            verbose: false,
        }
    }

    fn attach_state(
        &mut self,
        intent_state: &forest_grpc_interface::ReleaseIntentState,
        plan_outputs: &BTreeMap<String, forest_grpc_interface::GetPlanOutputResponse>,
        stages_filter: Option<&str>,
    ) {
        let stages: Vec<StageView> = intent_state
            .stages
            .iter()
            .filter(|s| stages_filter.map(|sf| s.stage_id == sf).unwrap_or(true))
            .map(|s| StageView {
                stage_id: s.stage_id.clone(),
                stage_type: stage_type_name(s.stage_type).to_string(),
                status: stage_status_name(s.status).to_string(),
                started_at: s.started_at.clone(),
                completed_at: s.completed_at.clone(),
                error_message: s.error_message.clone(),
                approval_status: s.approval_status.clone(),
                approval_reason: s.approval_reason.clone(),
                policy: plan_outputs
                    .get(&s.stage_id)
                    .and_then(|p| p.policy_decision.as_ref())
                    .map(PolicyDecisionView::from),
            })
            .collect();

        let steps: Vec<&forest_grpc_interface::ReleaseStepState> = intent_state
            .steps
            .iter()
            .filter(|s| {
                stages_filter
                    .map(|sf| s.stage_id.as_deref() == Some(sf))
                    .unwrap_or(true)
            })
            .collect();
        let destinations: Vec<DestView> = latest_step_per_destination(&steps)
            .into_iter()
            .map(|s| DestView {
                destination: s.destination_name.clone(),
                environment: s.environment.clone(),
                status: s.status.clone(),
                error_message: s.error_message.clone(),
                stage_id: s.stage_id.clone(),
                attempt: s.attempt,
                interruptions: s.interruptions.clone(),
                signals: Vec::new(),
            })
            .collect();

        let policy_stages: Vec<&str> = intent_state
            .stages
            .iter()
            .filter(|s| is_policy_stage(s.stage_type))
            .map(|s| s.stage_id.as_str())
            .collect();
        let plan_views: Vec<PlanView> = plan_outputs
            .iter()
            .filter(|(stage_id, _)| !policy_stages.contains(&stage_id.as_str()))
            .map(|(stage_id, resp)| PlanView {
                stage_id: stage_id.clone(),
                status: resp.status.clone(),
                outputs: resp
                    .outputs
                    .iter()
                    .map(|o| PlanDestView {
                        destination: o.destination_name.clone(),
                        status: o.status.clone(),
                        plan_output: o.plan_output.clone(),
                    })
                    .collect(),
            })
            .collect();
        self.stages = stages;
        self.destinations = destinations;
        self.plan_outputs = plan_views;
    }

    fn attach_signals(&mut self, signals: &[forest_grpc_interface::Signal]) {
        for d in &mut self.destinations {
            d.signals = signals
                .iter()
                .filter(|s| s.destination == d.destination && s.environment == d.environment)
                .map(|s| SignalView {
                    name: s.name.clone(),
                    status: signal_status_name(s.status).to_string(),
                    detail: s.detail.clone(),
                    observed_at: s.observed_at.clone(),
                    reported_by: s.reported_by.clone(),
                })
                .collect();
        }
    }

    fn attach_logs(&mut self, buffers: &BTreeMap<String, Vec<DestLog>>) {
        self.logs = buffers
            .iter()
            .map(|(dest, lines)| DestLogView {
                destination: dest.clone(),
                lines: lines
                    .iter()
                    .map(|l| LogLineView {
                        line: l.line.clone(),
                        timestamp: l.timestamp.clone(),
                        channel: if l.stderr { "stderr" } else { "stdout" },
                    })
                    .collect(),
            })
            .collect();
    }

    fn render_header(&self) -> String {
        use std::fmt::Write;
        let mut out = String::new();
        let _ = writeln!(out, "release: {}", self.slug);
        let _ = writeln!(out, "  intent:      {}", self.release_intent_id);
        let _ = writeln!(out, "  project:     {}", self.project);
        let _ = writeln!(out, "  created:     {}", self.created_at);
        let _ = writeln!(out, "  title:       {}", self.title);
        if let Some(desc) = &self.description
            && !desc.is_empty()
        {
            let _ = writeln!(out, "  description: {desc}");
        }
        if let Some(user) = &self.actor.user {
            let email = self
                .actor
                .email
                .as_deref()
                .map(|e| format!(" <{e}>"))
                .unwrap_or_default();
            let _ = writeln!(out, "  actor:       {user}{email}");
        }
        if let Some(sha) = &self.source.commit_sha {
            let branch = self
                .source
                .branch
                .as_deref()
                .map(|b| format!(" ({b})"))
                .unwrap_or_default();
            let _ = writeln!(out, "  source:      {sha}{branch}");
        }
        if let Some(version) = &self.source.version {
            let _ = writeln!(out, "  version:     {version}");
        }
        out.push('\n');
        out
    }

    fn render_body(&self, log_buffers: &BTreeMap<String, Vec<DestLog>>) -> String {
        use std::fmt::Write;
        let mut out = String::new();

        if !self.stages.is_empty() {
            let _ = writeln!(out, "stages:");
            for s in &self.stages {
                render_stage(&mut out, s);
                if let Some(policy) = &s.policy {
                    if s.stage_type == "policy" {
                        render_policy_stage(&mut out, policy, self.verbose);
                    } else {
                        render_policy(&mut out, policy, self.verbose);
                    }
                }
            }
            out.push('\n');
        }

        if !self.destinations.is_empty() {
            let _ = writeln!(out, "destinations:");
            for d in &self.destinations {
                render_destination(&mut out, d);
            }
            out.push('\n');
        }

        let plan_has_content = self
            .plan_outputs
            .iter()
            .any(|p| p.outputs.iter().any(|o| !o.plan_output.is_empty()));
        if plan_has_content {
            let _ = writeln!(out, "plan output:");
            for plan in &self.plan_outputs {
                if !plan.outputs.iter().any(|o| !o.plan_output.is_empty()) {
                    continue;
                }
                let _ = writeln!(out, "  stage {} [{}]:", plan.stage_id, plan.status);
                for o in &plan.outputs {
                    if o.plan_output.is_empty() {
                        continue;
                    }
                    let _ = writeln!(out, "    {} [{}]:", o.destination, o.status);
                    for line in o.plan_output.lines() {
                        let _ = writeln!(out, "      {line}");
                    }
                }
            }
            out.push('\n');
        }

        if !log_buffers.is_empty() {
            let _ = writeln!(out, "logs:");
            for (dest, lines) in log_buffers {
                let _ = writeln!(out, "  {dest}:");
                for line in lines {
                    let _ = writeln!(out, "    {}", line.line);
                }
            }
        }

        out
    }
}

fn render_logs_only(plan_outputs: &[PlanView], log_buffers: &BTreeMap<String, Vec<DestLog>>) {
    for plan in plan_outputs {
        for o in &plan.outputs {
            if o.plan_output.is_empty() {
                continue;
            }
            println!(
                "# plan: {} stage={} ({})",
                o.destination, plan.stage_id, o.status
            );
            println!("{}", o.plan_output);
        }
    }
    for (dest, lines) in log_buffers {
        println!("# deploy: {dest}");
        for line in lines {
            if line.stderr {
                eprintln!("{}", line.line);
            } else {
                println!("{}", line.line);
            }
        }
    }
}

/// One row per destination, chosen the way Forage's release page chooses it: the page and this
/// command must not disagree about a destination's state, so a step that was assigned but never
/// started counts by its assignment and equal times keep the first the server sent.
fn latest_step_per_destination<'a>(
    steps: &[&'a forest_grpc_interface::ReleaseStepState],
) -> Vec<&'a forest_grpc_interface::ReleaseStepState> {
    fn recency(s: &forest_grpc_interface::ReleaseStepState) -> &str {
        s.completed_at
            .as_deref()
            .or(s.started_at.as_deref())
            .or(s.assigned_at.as_deref())
            .or(s.queued_at.as_deref())
            .unwrap_or("")
    }
    let mut latest: Vec<&'a forest_grpc_interface::ReleaseStepState> = Vec::new();
    for &step in steps {
        match latest.iter_mut().find(|l| {
            l.environment == step.environment && l.destination_name == step.destination_name
        }) {
            Some(l) if recency(step) > recency(l) => *l = step,
            Some(_) => {}
            None => latest.push(step),
        }
    }
    latest
}

fn render_destination(out: &mut String, d: &DestView) {
    use std::fmt::Write;
    let stage = d
        .stage_id
        .as_deref()
        .map(|s| format!(" ({s})"))
        .unwrap_or_default();
    let _ = writeln!(
        out,
        "  {icon} [{env}] {dest} [{status}]{stage}",
        icon = stage_icon(&d.status),
        env = d.environment,
        dest = d.destination,
        status = d.status,
    );
    if let Some(attempt) = d.attempt {
        let _ = writeln!(out, "    attempt {attempt}");
    }
    for reason in &d.interruptions {
        let _ = writeln!(out, "    ↻ {reason}");
    }
    if let Some(err) = &d.error_message {
        let label = if d.status == "QUEUED" {
            "blocked"
        } else {
            "error"
        };
        let _ = writeln!(out, "    {label}: {err}");
    }
    for s in &d.signals {
        let _ = writeln!(
            out,
            "    {icon} {name} [{status}] {detail}",
            icon = signal_icon(&s.status),
            name = s.name,
            status = s.status,
            detail = s.detail,
        );
    }
}

fn signal_status_name(status: i32) -> &'static str {
    use forest_grpc_interface::HealthStatus;
    match HealthStatus::try_from(status) {
        Ok(HealthStatus::Healthy) => "HEALTHY",
        Ok(HealthStatus::Progressing) => "PROGRESSING",
        Ok(HealthStatus::Degraded) => "DEGRADED",
        Ok(HealthStatus::Unhealthy) => "UNHEALTHY",
        Ok(HealthStatus::Missing) => "MISSING",
        Ok(HealthStatus::Unspecified) | Err(_) => "UNSPECIFIED",
    }
}

fn signal_icon(status: &str) -> &'static str {
    match status {
        "HEALTHY" => "✓",
        "PROGRESSING" => "▶",
        "DEGRADED" => "⚠",
        "UNHEALTHY" | "MISSING" => "✗",
        _ => "•",
    }
}

fn is_stale(error_message: Option<&str>) -> bool {
    error_message.is_some_and(|m| m.starts_with("stale: "))
}

fn render_stage(out: &mut String, s: &StageView) {
    use std::fmt::Write;
    let awaiting = s.approval_status.as_deref() == Some("AWAITING_APPROVAL");
    let stale = awaiting && is_stale(s.error_message.as_deref());
    let _ = writeln!(
        out,
        "  {icon} {sid}: {st}({started}) [{status}{approval}]",
        icon = if stale {
            "⇥"
        } else if awaiting {
            "⏸"
        } else {
            stage_icon(&s.status)
        },
        sid = s.stage_id,
        st = s.stage_type,
        started = s.started_at.as_deref().unwrap_or(""),
        status = s.status,
        approval = if stale {
            ", STALE"
        } else if awaiting {
            ", AWAITING_APPROVAL"
        } else {
            ""
        },
    );
    if let Some(reason) = &s.approval_reason {
        let _ = writeln!(out, "    {reason}");
    }
    if let Some(err) = &s.error_message {
        if stale {
            let _ = writeln!(out, "    {err}");
            return;
        }
        let label = match s.status.as_str() {
            "PENDING" => "blocked",
            "ACTIVE" => "waiting",
            _ => "error",
        };
        let _ = writeln!(out, "    {label}: {err}");
    }
}

fn render_policy(out: &mut String, p: &PolicyDecisionView, verbose: bool) {
    use std::fmt::Write;
    let verdict = match (p.outcome.as_str(), &p.route) {
        ("approve", _) => "approve".to_string(),
        ("require_human", _) => "require a person".to_string(),
        ("deny", _) => "deny".to_string(),
        ("route", Some(route)) => format!("route to {route}"),
        (other, _) => other.to_string(),
    };
    let verdict = if p.enforced {
        format!("decided: {verdict}")
    } else {
        format!("would {verdict}")
    };
    let _ = writeln!(
        out,
        "    policy ({mode}): {verdict} — {reason}{used}",
        mode = p.mode,
        reason = p.reason,
        used = policies_used(p),
    );
    if verbose {
        render_evaluations(out, p);
    }
}

/// A policy stage says which route it took, or in shadow would have taken.
fn render_policy_stage(out: &mut String, p: &PolicyDecisionView, verbose: bool) {
    use std::fmt::Write;
    let verdict = match (&p.stage_route, p.outcome.as_str()) {
        (Some(route), _) => format!("route {route}"),
        (None, "require_human") => "wait for a person".to_string(),
        (None, "deny") => "deny".to_string(),
        (None, "approve") => "continue".to_string(),
        (None, other) => other.to_string(),
    };
    let verdict = if p.enforced {
        format!("decided: {verdict}")
    } else {
        format!("would {verdict}")
    };
    let _ = writeln!(
        out,
        "    policy stage ({mode}): {verdict} — {reason}{used}",
        mode = p.mode,
        reason = p.reason,
        used = policies_used(p),
    );
    if verbose {
        render_evaluations(out, p);
    }
}

fn policies_used(p: &PolicyDecisionView) -> String {
    let mut used: Vec<String> = Vec::new();
    for e in &p.evaluations {
        let id = policy_id(e);
        if !used.contains(&id) {
            used.push(id);
        }
    }
    if used.is_empty() {
        String::new()
    } else {
        format!(" [{}]", used.join(", "))
    }
}

fn render_evaluations(out: &mut String, p: &PolicyDecisionView) {
    use std::fmt::Write;
    for e in &p.evaluations {
        let on = if e.destination.is_empty() {
            String::new()
        } else {
            format!(" on {}", e.destination)
        };
        let _ = writeln!(
            out,
            "      {id}{on}: {outcome} — {reason} ({ms} ms)",
            id = policy_id(e),
            outcome = e.outcome,
            reason = e.reason,
            ms = e.duration_ms,
        );
        if let Some(err) = &e.error {
            let _ = writeln!(out, "        error: {err}");
        }
    }
}

fn policy_id(e: &PolicyEvaluationView) -> String {
    let version = e.version.map(|v| format!("@v{v}")).unwrap_or_default();
    let hash = e
        .hash
        .as_deref()
        .map(|h| format!(" sha256:{}", &h[..h.len().min(8)]))
        .unwrap_or_default();
    format!("{}{version}{hash}", e.policy)
}

fn stage_icon(status: &str) -> &'static str {
    match status {
        "SUCCEEDED" => "✓",
        "ACTIVE" | "RUNNING" | "ASSIGNED" => "▶",
        "FAILED" | "CANCELLED" | "TIMED_OUT" => "✗",
        "SUPERSEDED" => "⇥",
        "PENDING" | "QUEUED" => "◌",
        _ => "•",
    }
}

fn is_plan_stage(stage_type: i32) -> bool {
    stage_type == forest_grpc_interface::PipelineRunStageType::Plan as i32
}

fn is_policy_stage(stage_type: i32) -> bool {
    stage_type == forest_grpc_interface::PipelineRunStageType::Policy as i32
}

fn stage_type_name(stage_type: i32) -> &'static str {
    match forest_grpc_interface::PipelineRunStageType::try_from(stage_type) {
        Ok(forest_grpc_interface::PipelineRunStageType::Deploy) => "deploy",
        Ok(forest_grpc_interface::PipelineRunStageType::Wait) => "wait",
        Ok(forest_grpc_interface::PipelineRunStageType::Plan) => "plan",
        Ok(forest_grpc_interface::PipelineRunStageType::Policy) => "policy",
        _ => "unknown",
    }
}

fn stage_status_name(status: i32) -> &'static str {
    match forest_grpc_interface::PipelineRunStageStatus::try_from(status) {
        Ok(forest_grpc_interface::PipelineRunStageStatus::Pending) => "PENDING",
        Ok(forest_grpc_interface::PipelineRunStageStatus::Active) => "ACTIVE",
        Ok(forest_grpc_interface::PipelineRunStageStatus::Succeeded) => "SUCCEEDED",
        Ok(forest_grpc_interface::PipelineRunStageStatus::Failed) => "FAILED",
        Ok(forest_grpc_interface::PipelineRunStageStatus::Cancelled) => "CANCELLED",
        Ok(forest_grpc_interface::PipelineRunStageStatus::Superseded) => "SUPERSEDED",
        Ok(forest_grpc_interface::PipelineRunStageStatus::Skipped) => "SKIPPED",
        Ok(forest_grpc_interface::PipelineRunStageStatus::AwaitingApproval) => "AWAITING_APPROVAL",
        _ => "UNSPECIFIED",
    }
}

async fn organisation(state: &State, hint: Option<&str>) -> anyhow::Result<String> {
    if let Some(organisation) = hint {
        return Ok(organisation.into());
    }
    let resp = state
        .grpc_client()
        .list_my_organisations("")
        .await
        .context("list organisations")?;
    if resp.organisations.is_empty() {
        anyhow::bail!("no organisations available");
    }
    if resp.organisations.len() == 1 {
        return Ok(resp.organisations.into_iter().next().unwrap().name);
    }
    anyhow::ensure!(
        std::io::stdin().is_terminal(),
        "pass --organisation when you have more than one organisation"
    );
    let names: Vec<String> = resp.organisations.into_iter().map(|o| o.name).collect();
    Ok(inquire::Select::new("Organisation:", names).prompt()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn intent(id: &str) -> forest_grpc_interface::ReleaseIntentState {
        forest_grpc_interface::ReleaseIntentState {
            release_intent_id: id.into(),
            project: "crowdin-sync".into(),
            ..Default::default()
        }
    }

    #[test]
    fn the_eight_characters_project_releases_prints_are_an_intent_prefix() {
        assert!(is_intent_prefix("3f2a9c1b"));
        assert!(is_intent_prefix("3F2A9C1B-77"));
        assert!(!is_intent_prefix("3f2a9c1"));
        assert!(!is_intent_prefix("drowsily-liberated-markhor"));
        assert!(!is_intent_prefix("deadbeef-cafe-x"));
    }

    #[test]
    fn a_unique_prefix_resolves_to_its_intent() {
        let found = find_intent(
            vec![
                intent("3f2a9c1b-0000-4000-8000-000000000001"),
                intent("7e11aa02-0000-4000-8000-000000000002"),
            ],
            &IntentLookup::Prefix("7e11aa02".into()),
            "understory/crowdin-sync",
        )
        .unwrap();
        assert_eq!(
            found.release_intent_id,
            "7e11aa02-0000-4000-8000-000000000002"
        );
    }

    #[test]
    fn an_ambiguous_prefix_lists_the_candidates() {
        let err = find_intent(
            vec![
                intent("3f2a9c1b-0000-4000-8000-000000000001"),
                intent("3f2a9c1b-0000-4000-8000-000000000002"),
            ],
            &IntentLookup::Prefix("3f2a9c1b".into()),
            "understory",
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("matches 2 release intents"), "{err}");
        assert!(
            err.contains("3f2a9c1b-0000-4000-8000-000000000002"),
            "{err}"
        );
    }

    #[test]
    fn an_unknown_prefix_says_where_it_looked() {
        let err = find_intent(
            vec![intent("3f2a9c1b-0000-4000-8000-000000000001")],
            &IntentLookup::Prefix("00000000".into()),
            "understory/crowdin-sync",
        )
        .unwrap_err()
        .to_string();
        assert_eq!(
            err,
            "no release intent in understory/crowdin-sync starts with '00000000'"
        );
    }

    fn succeeded_destination(signals: Vec<SignalView>) -> DestView {
        DestView {
            destination: "flux-prod".into(),
            environment: "prod".into(),
            status: "SUCCEEDED".into(),
            error_message: None,
            stage_id: None,
            attempt: None,
            interruptions: Vec::new(),
            signals,
        }
    }

    fn step(
        stage: &str,
        status: &str,
        completed_at: &str,
    ) -> forest_grpc_interface::ReleaseStepState {
        forest_grpc_interface::ReleaseStepState {
            completed_at: Some(completed_at.into()),
            ..unstarted(stage, status)
        }
    }

    /// A step the server has not completed, started or assigned.
    fn unstarted(stage: &str, status: &str) -> forest_grpc_interface::ReleaseStepState {
        forest_grpc_interface::ReleaseStepState {
            stage_id: Some(stage.into()),
            destination_name: "dash0".into(),
            environment: "prod".into(),
            status: status.into(),
            ..Default::default()
        }
    }

    fn a_stage(
        stage_id: &str,
        status: forest_grpc_interface::PipelineRunStageStatus,
    ) -> forest_grpc_interface::PipelineStageState {
        forest_grpc_interface::PipelineStageState {
            stage_id: stage_id.into(),
            stage_type: forest_grpc_interface::PipelineRunStageType::Deploy as i32,
            status: status as i32,
            ..Default::default()
        }
    }

    /// The rows `release show` would print for these steps and stages.
    fn output_of(
        steps: Vec<forest_grpc_interface::ReleaseStepState>,
        stages: Vec<forest_grpc_interface::PipelineStageState>,
        stages_filter: Option<&str>,
    ) -> ShowOutput {
        let mut out = ShowOutput {
            slug: "comfortingly-worthy-groundhog".into(),
            release_intent_id: "3f2a9c1b-0000-4000-8000-000000000001".into(),
            artifact_id: String::new(),
            project: "understory/crowdin-sync".into(),
            created_at: String::new(),
            title: String::new(),
            description: None,
            actor: ActorRef {
                user: None,
                email: None,
                source_type: None,
                run_url: None,
            },
            source: SourceRef {
                commit_sha: None,
                branch: None,
                repo_url: None,
                version: None,
            },
            stages: Vec::new(),
            destinations: Vec::new(),
            plan_outputs: Vec::new(),
            logs: Vec::new(),
            awaiting_approval: Vec::new(),
            in_progress: false,
            verbose: false,
        };
        out.attach_state(
            &forest_grpc_interface::ReleaseIntentState {
                stages,
                steps,
                ..Default::default()
            },
            &BTreeMap::new(),
            stages_filter,
        );
        out
    }

    fn shown(out: &ShowOutput) -> Vec<(&str, &str, Option<&str>)> {
        out.destinations
            .iter()
            .map(|d| {
                (
                    d.destination.as_str(),
                    d.status.as_str(),
                    d.stage_id.as_deref(),
                )
            })
            .collect()
    }

    fn shown_stages(out: &ShowOutput) -> Vec<&str> {
        out.stages.iter().map(|s| s.stage_id.as_str()).collect()
    }

    #[test]
    fn a_destination_planned_then_applied_shows_once_with_the_apply_result() {
        let plan = step("plan-prod", "SUCCEEDED", "2026-12-09T11:03:50+00:00");
        let deploy = step("deploy-prod", "FAILED", "2026-12-09T11:29:35+00:00");
        let other = forest_grpc_interface::ReleaseStepState {
            destination_name: "dash0-dev".into(),
            ..plan.clone()
        };

        for steps in [
            vec![plan.clone(), deploy.clone(), other.clone()],
            vec![deploy, plan, other],
        ] {
            let out = output_of(steps, Vec::new(), None);
            assert_eq!(
                shown(&out),
                [
                    ("dash0", "FAILED", Some("deploy-prod")),
                    ("dash0-dev", "SUCCEEDED", Some("plan-prod")),
                ]
            );
        }
    }

    #[test]
    fn the_stage_filter_picks_the_earlier_step_before_the_collapse() {
        let plan = step("plan-prod", "SUCCEEDED", "2026-12-09T11:03:50+00:00");
        let deploy = step("deploy-prod", "FAILED", "2026-12-09T11:29:35+00:00");
        let stages = vec![
            a_stage(
                "plan-prod",
                forest_grpc_interface::PipelineRunStageStatus::Succeeded,
            ),
            a_stage(
                "deploy-prod",
                forest_grpc_interface::PipelineRunStageStatus::Failed,
            ),
        ];

        let all = output_of(vec![plan.clone(), deploy.clone()], stages.clone(), None);
        assert_eq!(shown(&all), [("dash0", "FAILED", Some("deploy-prod"))]);
        assert_eq!(shown_stages(&all), ["plan-prod", "deploy-prod"]);

        let plan_only = output_of(vec![plan, deploy], stages, Some("plan-prod"));
        assert_eq!(
            shown(&plan_only),
            [("dash0", "SUCCEEDED", Some("plan-prod"))]
        );
        assert_eq!(shown_stages(&plan_only), ["plan-prod"]);
    }

    #[test]
    fn equal_or_missing_times_keep_the_first_step_the_server_sent() {
        let plan = step("plan-prod", "SUCCEEDED", "2026-12-09T11:03:50+00:00");
        let same_moment = step("deploy-prod", "FAILED", "2026-12-09T11:03:50+00:00");
        assert_eq!(
            shown(&output_of(
                vec![plan.clone(), same_moment.clone()],
                Vec::new(),
                None
            )),
            [("dash0", "SUCCEEDED", Some("plan-prod"))]
        );
        assert_eq!(
            shown(&output_of(vec![same_moment, plan], Vec::new(), None)),
            [("dash0", "FAILED", Some("deploy-prod"))]
        );

        let undated_plan = unstarted("plan-prod", "SUCCEEDED");
        let undated_deploy = unstarted("deploy-prod", "FAILED");
        assert_eq!(
            shown(&output_of(
                vec![undated_plan.clone(), undated_deploy.clone()],
                Vec::new(),
                None
            )),
            [("dash0", "SUCCEEDED", Some("plan-prod"))]
        );
        assert_eq!(
            shown(&output_of(
                vec![undated_deploy, undated_plan],
                Vec::new(),
                None
            )),
            [("dash0", "FAILED", Some("deploy-prod"))]
        );
    }

    #[test]
    fn a_step_assigned_but_never_started_is_ordered_by_its_assignment() {
        let assigned = forest_grpc_interface::ReleaseStepState {
            queued_at: Some("2026-12-09T11:02:14+00:00".into()),
            assigned_at: Some("2026-12-09T11:02:30+00:00".into()),
            ..unstarted("deploy-prod", "QUEUED")
        };
        let finished_first = step("plan-prod", "SUCCEEDED", "2026-12-09T11:02:20+00:00");

        for steps in [
            vec![finished_first.clone(), assigned.clone()],
            vec![assigned.clone(), finished_first],
        ] {
            let out = output_of(steps, Vec::new(), None);
            assert_eq!(shown(&out), [("dash0", "QUEUED", Some("deploy-prod"))]);
        }

        let queued_only = forest_grpc_interface::ReleaseStepState {
            queued_at: Some("2026-12-09T11:02:14+00:00".into()),
            ..assigned
        };
        let out = output_of(
            vec![unstarted("deploy-prod", "FAILED"), queued_only.clone()],
            Vec::new(),
            None,
        );
        assert_eq!(shown(&out), [("dash0", "QUEUED", Some("deploy-prod"))]);
    }

    #[test]
    fn a_destination_row_names_the_stage_it_shows() {
        let mut out = String::new();
        render_destination(
            &mut out,
            &DestView {
                status: "FAILED".into(),
                stage_id: Some("deploy-prod".into()),
                ..succeeded_destination(Vec::new())
            },
        );
        assert_eq!(
            out.lines().next(),
            Some("  ✗ [prod] flux-prod [FAILED] (deploy-prod)")
        );
    }

    #[test]
    fn a_retried_destination_shows_its_attempt_and_each_interruption() {
        let mut out = String::new();
        render_destination(
            &mut out,
            &DestView {
                status: "RUNNING".into(),
                attempt: Some(2),
                interruptions: vec![
                    "attempt 1 interrupted: apply step: its forest-server replica stopped renewing \
                     its lease (terraform exit: unknown); attempt 2 re-plans to check what the \
                     interrupted apply left"
                        .into(),
                ],
                ..succeeded_destination(Vec::new())
            },
        );
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(lines[0], "  ▶ [prod] flux-prod [RUNNING]");
        assert_eq!(lines[1], "    attempt 2");
        assert!(
            lines[2].starts_with("    ↻ attempt 1 interrupted: apply"),
            "{}",
            lines[2]
        );
    }

    #[test]
    fn a_degraded_reconcile_shows_under_a_succeeded_destination() {
        let mut out = String::new();
        render_destination(
            &mut out,
            &succeeded_destination(vec![SignalView {
                name: "reconcile".into(),
                status: "DEGRADED".into(),
                detail: "reconcile webhook failed after 4 attempt(s)".into(),
                observed_at: String::new(),
                reported_by: "forest/flux@1".into(),
            }]),
        );
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(lines[0], "  ✓ [prod] flux-prod [SUCCEEDED]");
        assert_eq!(
            lines[1],
            "    ⚠ reconcile [DEGRADED] reconcile webhook failed after 4 attempt(s)"
        );
    }

    fn plan_stage(approval_status: Option<&str>) -> StageView {
        StageView {
            stage_id: "plan-prod".into(),
            stage_type: "plan".into(),
            status: "ACTIVE".into(),
            started_at: Some("2026-09-24T21:12:30Z".into()),
            completed_at: None,
            error_message: None,
            approval_status: approval_status.map(Into::into),
            approval_reason: None,
            policy: None,
        }
    }

    fn shadow_decision() -> PolicyDecisionView {
        PolicyDecisionView {
            outcome: "approve".into(),
            route: None,
            stage_route: None,
            reason: "only images move".into(),
            mode: "shadow".into(),
            enforced: false,
            evaluations: vec![PolicyEvaluationView {
                destination: "prod-eu".into(),
                policy: "image-only".into(),
                version: Some(3),
                hash: Some("abcd1234ef".into()),
                outcome: "approve".into(),
                reason: "only images move".into(),
                error: None,
                duration_ms: 2,
            }],
        }
    }

    #[test]
    fn a_shadow_decision_says_what_the_policies_would_have_done() {
        let mut out = String::new();
        render_policy(&mut out, &shadow_decision(), false);
        assert_eq!(
            out,
            "    policy (shadow): would approve — only images move \
             [image-only@v3 sha256:abcd1234]\n"
        );
    }

    #[test]
    fn a_shadow_policy_stage_says_which_route_it_would_take() {
        let mut out = String::new();
        let mut decision = shadow_decision();
        decision.stage_route = Some("via-staging".into());
        render_policy_stage(&mut out, &decision, false);
        assert_eq!(
            out,
            "    policy stage (shadow): would route via-staging — only images move \
             [image-only@v3 sha256:abcd1234]\n"
        );

        let mut out = String::new();
        decision.stage_route = None;
        decision.outcome = "deny".into();
        decision.reason = "not today".into();
        render_policy_stage(&mut out, &decision, false);
        assert!(
            out.starts_with("    policy stage (shadow): would deny — not today"),
            "{out}"
        );
    }

    #[test]
    fn verbose_lists_each_policy_on_each_destination() {
        let mut out = String::new();
        let mut decision = shadow_decision();
        decision.outcome = "require_human".into();
        decision.reason = "policy `gone` does not exist".into();
        decision.evaluations.push(PolicyEvaluationView {
            destination: "prod-eu".into(),
            policy: "gone".into(),
            version: None,
            hash: None,
            outcome: "require_human".into(),
            reason: "policy `gone` does not exist".into(),
            error: Some("policy `gone` does not exist".into()),
            duration_ms: 0,
        });
        render_policy(&mut out, &decision, true);
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(
            lines[0],
            "    policy (shadow): would require a person — policy `gone` does not exist \
             [image-only@v3 sha256:abcd1234, gone]"
        );
        assert_eq!(
            lines[1],
            "      image-only@v3 sha256:abcd1234 on prod-eu: approve — only images move (2 ms)"
        );
        assert_eq!(
            lines[2],
            "      gone on prod-eu: require_human — policy `gone` does not exist (0 ms)"
        );
        assert_eq!(lines[3], "        error: policy `gone` does not exist");
    }

    #[test]
    fn a_parked_plan_stage_says_it_is_awaiting_approval() {
        let mut out = String::new();
        render_stage(&mut out, &plan_stage(Some("AWAITING_APPROVAL")));
        assert_eq!(
            out,
            "  ⏸ plan-prod: plan(2026-09-24T21:12:30Z) [ACTIVE, AWAITING_APPROVAL]\n"
        );
    }

    #[test]
    fn a_destination_without_signals_renders_as_before() {
        let mut out = String::new();
        render_destination(&mut out, &succeeded_destination(Vec::new()));
        assert_eq!(out, "  ✓ [prod] flux-prod [SUCCEEDED]\n");
    }

    #[test]
    fn unknown_wire_statuses_read_as_unspecified_rather_than_healthy() {
        assert_eq!(signal_status_name(0), "UNSPECIFIED");
        assert_eq!(signal_status_name(999), "UNSPECIFIED");
    }

    #[test]
    fn a_held_plan_stage_says_which_release_it_waits_for() {
        let mut out = String::new();
        render_stage(
            &mut out,
            &StageView {
                error_message: Some(
                    "waiting for release brave-otter to apply its plan for prod-eu before planning"
                        .into(),
                ),
                ..plan_stage(None)
            },
        );
        assert_eq!(
            out,
            "  ▶ plan-prod: plan(2026-09-24T21:12:30Z) [ACTIVE]\n    waiting: waiting for release \
             brave-otter to apply its plan for prod-eu before planning\n"
        );
    }

    #[test]
    fn a_stale_plan_stage_says_so_instead_of_offering_approval() {
        let mut out = String::new();
        let reason = "stale: release calm-heron planned prod-eu after this plan; \
                      reject it and release again to plan afresh";
        render_stage(
            &mut out,
            &StageView {
                error_message: Some(reason.into()),
                ..plan_stage(Some("AWAITING_APPROVAL"))
            },
        );
        assert_eq!(
            out,
            format!("  ⇥ plan-prod: plan(2026-09-24T21:12:30Z) [ACTIVE, STALE]\n    {reason}\n")
        );
    }

    #[test]
    fn a_running_plan_stage_renders_as_before() {
        let mut out = String::new();
        render_stage(&mut out, &plan_stage(None));
        assert_eq!(out, "  ▶ plan-prod: plan(2026-09-24T21:12:30Z) [ACTIVE]\n");
    }
}
