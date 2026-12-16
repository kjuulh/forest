//! GitHub publication data. The controller must establish repository binding,
//! trust and disclosure consent before supplying any trusted publication facts.

mod markdown;
mod pipeline;
#[cfg(test)]
mod tests;

use std::borrow::Cow;

use forest_plan_summary::PublicPlanSummary;

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum RenderError {
    #[error("installation and repository IDs must be positive")]
    InvalidRepositoryId,
    #[error("invalid repository path segment")]
    InvalidRepositoryPath,
    #[error("pull request number and lifecycle generation must be positive")]
    InvalidPrId,
    #[error("commit SHA must contain exactly 40 hexadecimal digits")]
    InvalidCommitSha,
    #[error("invalid Forest identifier")]
    InvalidForestId,
    #[error("invalid Forest HTTPS origin")]
    InvalidForestOrigin,
    #[error("publication label must contain 1 to 256 bytes")]
    InvalidLabel,
    #[error("annotation header or detail link exceeds the output budget")]
    OutputLimit,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepositoryTarget {
    installation_id: u64,
    repository_id: u64,
    owner: String,
    name: String,
}

impl RepositoryTarget {
    pub fn new(
        installation_id: u64,
        repository_id: u64,
        owner: String,
        name: String,
    ) -> Result<Self, RenderError> {
        if installation_id == 0 || repository_id == 0 {
            return Err(RenderError::InvalidRepositoryId);
        }
        if !valid_segment(&owner, 100) || !valid_segment(&name, 100) {
            return Err(RenderError::InvalidRepositoryPath);
        }
        Ok(Self {
            installation_id,
            repository_id,
            owner,
            name,
        })
    }

    pub fn installation_id(&self) -> u64 {
        self.installation_id
    }
    pub fn repository_id(&self) -> u64 {
        self.repository_id
    }
    pub fn owner(&self) -> &str {
        &self.owner
    }
    pub fn name(&self) -> &str {
        &self.name
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrTarget {
    repository: RepositoryTarget,
    number: u64,
    head_sha: CommitSha,
    generation: u64,
    project: Option<String>,
}

impl PrTarget {
    /// A check and comment of their own for one Forest project, so several
    /// projects released from the same pull request do not overwrite each other.
    pub fn for_project(mut self, project: &str) -> Result<Self, RenderError> {
        self.project = Some(ForestId::new(project)?.0.to_owned());
        Ok(self)
    }

    pub fn new(
        repository: RepositoryTarget,
        number: u64,
        head_sha: String,
        generation: u64,
    ) -> Result<Self, RenderError> {
        if number == 0 || generation == 0 {
            return Err(RenderError::InvalidPrId);
        }
        Ok(Self {
            repository,
            number,
            head_sha: CommitSha::parse(&head_sha)?,
            generation,
            project: None,
        })
    }

    pub fn repository(&self) -> &RepositoryTarget {
        &self.repository
    }
    pub fn number(&self) -> u64 {
        self.number
    }
    pub fn head_sha(&self) -> &str {
        self.head_sha.as_str()
    }
    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn check_name(&self) -> String {
        match &self.project {
            Some(project) => format!("Forest / {project} PR #{} rollout", self.number),
            None => format!("Forest / PR #{} rollout", self.number),
        }
    }

    pub fn comment_marker(&self) -> String {
        let project = self.project.iter().flat_map(|project| [":", project]);
        format!(
            "<!-- forest:pr-annotation:v1:{}:{}:{}{} -->",
            self.repository.installation_id,
            self.repository.repository_id,
            self.number,
            project.collect::<String>()
        )
    }

    pub fn external_id(&self) -> String {
        let project = self
            .project
            .iter()
            .flat_map(|project| ["/project/", project]);
        format!(
            "forest/pr-annotation/v1/{}/{}/{}/{}/{}{}",
            self.repository.installation_id,
            self.repository.repository_id,
            self.number,
            self.head_sha(),
            self.generation,
            project.collect::<String>()
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommitSha([u8; 40]);

impl CommitSha {
    pub fn parse(value: &str) -> Result<Self, RenderError> {
        let mut bytes: [u8; 40] = value
            .as_bytes()
            .try_into()
            .map_err(|_| RenderError::InvalidCommitSha)?;
        if !bytes.iter().all(u8::is_ascii_hexdigit) {
            return Err(RenderError::InvalidCommitSha);
        }
        bytes.make_ascii_lowercase();
        Ok(Self(bytes))
    }

    pub fn as_str(&self) -> &str {
        std::str::from_utf8(&self.0).expect("validated hexadecimal SHA")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckState {
    InProgress,
    Completed(CheckConclusion),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckConclusion {
    Success,
    Failure,
    Neutral,
    Cancelled,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum CheckPhase {
    Preview,
    Merged,
    Other,
}

pub struct RenderedAnnotation<'target> {
    target: &'target PrTarget,
    comment_body: String,
    check_name_override: Option<&'static str>,
    check_title: &'static str,
    check_summary: String,
    check_state: CheckState,
    phase: CheckPhase,
    details_url: Option<String>,
}

impl<'target> RenderedAnnotation<'target> {
    pub fn target(&self) -> &'target PrTarget {
        self.target
    }
    pub fn comment_body(&self) -> &str {
        &self.comment_body
    }
    pub fn check_name(&self) -> Cow<'static, str> {
        match self.check_name_override {
            Some(name) => Cow::Borrowed(name),
            None => Cow::Owned(self.target.check_name()),
        }
    }
    pub fn check_title(&self) -> &str {
        self.check_title
    }
    pub fn check_summary(&self) -> &str {
        &self.check_summary
    }
    pub fn check_state(&self) -> CheckState {
        self.check_state
    }
    pub fn phase(&self) -> CheckPhase {
        self.phase
    }
    pub fn details_url(&self) -> Option<&str> {
        self.details_url.as_deref()
    }
}

/// A label already approved for disclosure by the controller. Validation bounds
/// size; escaping in the renderer is not a substitute for disclosure approval.
#[derive(Clone, Copy)]
pub struct Label<'a>(&'a str);

impl<'a> Label<'a> {
    pub fn new(value: &'a str) -> Result<Self, RenderError> {
        if value.is_empty() || value.len() > 256 {
            return Err(RenderError::InvalidLabel);
        }
        Ok(Self(value))
    }
}

/// One unescaped, non-traversing path segment used by authenticated Forest links.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct ForestId<'a>(&'a str);

impl<'a> ForestId<'a> {
    pub fn new(value: &'a str) -> Result<Self, RenderError> {
        if !valid_segment(value, 128) {
            return Err(RenderError::InvalidForestId);
        }
        Ok(Self(value))
    }
}

fn valid_segment(value: &str, max_bytes: usize) -> bool {
    !value.is_empty()
        && value.len() <= max_bytes
        && !matches!(value, "." | "..")
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

/// Trust the configured host, not a plan or PR-supplied URL. Only a bare HTTPS
/// DNS/IPv4 origin (optionally with a port and trailing slash) is accepted.
pub struct ForestOrigin {
    url: String,
    images: Option<pipeline::Images>,
}

impl ForestOrigin {
    pub fn new(value: &str) -> Result<Self, RenderError> {
        let value = value.strip_suffix('/').unwrap_or(value);
        let authority = value
            .strip_prefix("https://")
            .ok_or(RenderError::InvalidForestOrigin)?;
        let host = match authority.split_once(':') {
            Some((host, port)) if valid_origin_port(port) => host,
            Some(_) => return Err(RenderError::InvalidForestOrigin),
            None => authority,
        };
        if !valid_origin_dns_name(host) || !canonical_origin_address(host) {
            return Err(RenderError::InvalidForestOrigin);
        }
        Ok(Self {
            url: value.into(),
            images: None,
        })
    }
}

fn valid_origin_port(port: &str) -> bool {
    !port.is_empty()
        && port.len() <= 5
        && port.bytes().all(|b| b.is_ascii_digit())
        && port.parse::<u16>().is_ok_and(|port| port != 0)
}

fn valid_origin_dns_name(host: &str) -> bool {
    host.len() <= 253
        && host.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

fn canonical_origin_address(host: &str) -> bool {
    // Browsers reinterpret a numeric final label as IPv4, including forms
    // such as 0x7f. Accept only canonical dotted decimal in that case.
    let last = host.rsplit('.').next().unwrap_or_default();
    let ipv4_like = last.bytes().all(|b| b.is_ascii_digit())
        || last
            .get(..2)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("0x"));
    !ipv4_like || host.parse::<std::net::Ipv4Addr>().is_ok()
}

#[derive(Clone, Copy)]
pub struct ProjectRef<'a> {
    pub organisation: ForestId<'a>,
    pub project: ForestId<'a>,
}

#[derive(Clone, Copy)]
pub struct Scope<'a> {
    pub project: ProjectRef<'a>,
    pub environment: Label<'a>,
    pub destination: Label<'a>,
    pub root: Option<Label<'a>>,
}

pub enum AnnotationView<'a> {
    Untrusted,
    /// Only a verified GitHub Actions validation result, with no Forest plan.
    ValidationOnly(ValidationStatus),
    /// Terminal lifecycle notices that disclose no Forest metadata.
    PublicTerminal(PublicTerminal),
    Trusted {
        origin: &'a ForestOrigin,
        /// Authenticated landing page used when the GitHub output is truncated.
        project: ProjectRef<'a>,
        /// A preview comparison, not the actual post-merge pipeline.
        route: Option<RouteComparison<'a>>,
        rollout: Rollout<'a>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ValidationStatus {
    /// No authoritative success or failure for this revision has been established.
    Pending,
    Success,
    Failure,
}

#[derive(Clone, Copy)]
pub enum PublicTerminal {
    /// Cancels the old revision's check. The controller must not publish
    /// that revision's comment over the current revision's sticky comment.
    Superseded,
    ClosedUnmerged,
}

pub struct RouteComparison<'a> {
    pub target_branch: Label<'a>,
    pub base_sha: CommitSha,
    pub resolved_at: chrono::DateTime<chrono::Utc>,
    pub before: RouteSnapshot<'a>,
    pub candidate: RouteSnapshot<'a>,
    /// Supplied separately when the registered configuration differs from base.
    pub registered: Option<RouteSnapshot<'a>>,
}

#[derive(Clone, Copy)]
pub enum RouteSnapshot<'a> {
    Resolved(&'a [ResolvedRoute<'a>]),
    NoMatch,
    Unavailable(RouteUnavailable),
}

#[derive(Clone, Copy)]
pub enum RouteUnavailable {
    MergeConflict,
    CandidateUnavailable,
    ResolutionFailed,
    Stale,
}

#[derive(Clone, Copy)]
pub struct ResolvedRoute<'a> {
    pub trigger: Label<'a>,
    pub provenance: Provenance<'a>,
    pub pipeline: Option<Label<'a>>,
    pub disposition: RouteDisposition<'a>,
    /// Resolver's dependency order; use depends_on to distinguish parallel stages.
    pub stages: &'a [RouteStage<'a>],
}

#[derive(Clone, Copy)]
pub enum Provenance<'a> {
    Project,
    ProjectOverride,
    Preset(Label<'a>),
}

#[derive(Clone, Copy)]
pub enum RouteDisposition<'a> {
    Enabled(Scope<'a>),
    Disabled {
        target: RouteTarget<'a>,
        reason: DisabledReason,
    },
    Conditional {
        target: RouteTarget<'a>,
        first: Condition,
        additional: &'a [Condition],
    },
    EmptySelection {
        project: ProjectRef<'a>,
        environment: Option<Label<'a>>,
    },
}

/// A disabled or conditional trigger can be known before any destinations
/// have been selected. An enabled route, plan or execution uses exact scope.
#[derive(Clone, Copy)]
pub enum RouteTarget<'a> {
    Selected(Scope<'a>),
    Project {
        project: ProjectRef<'a>,
        environment: Option<Label<'a>>,
    },
}

#[derive(Clone, Copy)]
pub enum DisabledReason {
    TriggerDisabled,
    PipelineDisabled,
    MissingPipeline,
    BranchPolicy,
}

#[derive(Clone, Copy)]
pub enum Condition {
    MergeTitle,
    MergeMessage,
    MergeActor,
    SourceType,
    PlanFacts,
}

pub struct RouteStage<'a> {
    pub name: Label<'a>,
    pub depends_on: &'a [Label<'a>],
    pub gates: &'a [StageGate],
}

pub enum StageGate {
    BranchPolicy(PolicyMode),
    Soak,
    Approval(ApprovalPolicy),
}

pub enum PolicyMode {
    Shadow,
    Enforced,
}

pub enum ApprovalPolicy {
    Human,
    Automatic,
}

/// The stage a terminal failure or cancellation belongs to. A deployment
/// can stop before approval without invalidating the completed plan.
#[derive(Clone, Copy)]
pub enum PipelineStep {
    Plan,
    Approval,
    Deploy,
}

pub enum Rollout<'a> {
    Open {
        state: PreviewState,
        plans: &'a [PreviewPlan<'a>],
    },
    Merged {
        merge_sha: CommitSha,
        state: MergeState,
        step: PipelineStep,
        stages: &'a [StageProgress<'a>],
        /// Saved release plans are independent of the current stage activity.
        plans: &'a [PreviewPlan<'a>],
        preview: Option<PreviewPlan<'a>>,
    },
    /// An ordinary release, including a saved plan when Forest published one.
    Released {
        merge_sha: CommitSha,
        state: MergeState,
        project: ProjectRef<'a>,
        release: ForestId<'a>,
        stages: &'a [ReleaseStage<'a>],
        plans: &'a [PreviewPlan<'a>],
    },
    ClosedUnmerged,
}

#[derive(Clone, Copy)]
pub struct ReleaseStage<'a> {
    pub name: Label<'a>,
    pub environment: Option<Label<'a>>,
    pub status: StageStatus,
    pub intent: Label<'a>,
    pub approval_reason: Option<Label<'a>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StageStatus {
    Pending,
    Running,
    WaitingForApproval,
    Succeeded,
    Skipped,
    Failed,
    Rejected,
    Cancelled,
    Superseded,
}

#[derive(Clone, Copy)]
pub enum PreviewState {
    Pending,
    Ready,
    Failed,
    Unavailable,
    Stale,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MergeState {
    AwaitingRelease,
    Planning,
    WaitingForApproval,
    Approved,
    Rejected,
    Superseded,
    Stale,
    Applying,
    Finalizing,
    Succeeded,
    Failed,
    NoRollout,
    Cancelled,
}

#[derive(Clone, Copy)]
pub struct PreviewPlan<'a> {
    pub scope: Scope<'a>,
    pub release: ForestId<'a>,
    pub plan: PlanView<'a>,
    pub diff: Option<&'a forest_plan_summary::preview::PreviewDiff>,
}

#[derive(Clone, Copy)]
pub enum PlanView<'a> {
    Pending,
    Ready(&'a PublicPlanSummary),
    Failed(FailureReason),
    Unavailable,
    Stale,
}

#[derive(Clone, Copy)]
pub enum FailureReason {
    ExecutionFailed,
    TimedOut,
    UnsupportedSummary,
}

#[derive(Clone, Copy)]
pub struct StageProgress<'a> {
    pub scope: Scope<'a>,
    pub release: ForestId<'a>,
    pub intent: Label<'a>,
    pub stage: ForestId<'a>,
    pub approval: Option<Approval<'a>>,
    pub activity: StageActivity<'a>,
}

#[derive(Clone, Copy)]
pub struct Approval<'a> {
    pub eligible: &'a [Label<'a>],
    pub notified: &'a [Label<'a>],
    pub state: ApprovalState<'a>,
}

#[derive(Clone, Copy)]
pub enum ApprovalState<'a> {
    Waiting { review_stage: ForestId<'a> },
    Approved { actor: Label<'a> },
    Rejected { actor: Label<'a> },
}

#[derive(Clone, Copy)]
pub enum StageActivity<'a> {
    Pending,
    Approved,
    Rejected,
    Superseded,
    Plan(PlanView<'a>),
    Applying,
    /// A completed service deployment with no Terraform state or counts.
    Deployed,
    Applied {
        counts: Option<ApplyCounts>,
        state: AppliedState<'a>,
    },
    Failed {
        reason: FailureReason,
        partial_receipts: &'a [StateReceipt<'a>],
    },
    Interrupted {
        partial_receipts: &'a [StateReceipt<'a>],
    },
    Skipped,
    Cancelled,
}

/// Completed apply counts supplied by the controller, never copied from a plan.
#[derive(Clone, Copy)]
pub struct ApplyCounts {
    pub imported: u64,
    pub added: u64,
    pub changed: u64,
    pub destroyed: u64,
}

#[derive(Clone, Copy)]
pub enum AppliedState<'a> {
    Written {
        first: StateReceipt<'a>,
        later: &'a [StateReceipt<'a>],
    },
    NoWrite {
        starting_version: Label<'a>,
    },
    Unknown,
}

#[derive(Clone, Copy)]
pub struct StateReceipt<'a> {
    pub root: Label<'a>,
    pub execution: Label<'a>,
    pub fence: u64,
    pub state_version: Label<'a>,
    pub serial: u64,
    pub write_sequence: u64,
}

/// A release's state for one environment, for a check on the released commit
/// itself. Carries no pull request and nothing a stage did not report.
pub struct ReleaseCheck {
    pub title: &'static str,
    pub state: CheckState,
    pub waiting_for_approval: bool,
    pub summary: String,
    pub details_url: String,
}

pub fn render_release_check(
    origin: &ForestOrigin,
    project: ProjectRef<'_>,
    release: ForestId<'_>,
    state: MergeState,
    stages: &[ReleaseStage<'_>],
) -> Result<ReleaseCheck, RenderError> {
    markdown::release_check(origin, project, release, state, stages)
}

pub fn release_link(
    origin: &ForestOrigin,
    project: ProjectRef<'_>,
    release: ForestId<'_>,
) -> String {
    markdown::release_link(origin, project, release)
}

pub fn render<'target>(
    target: &'target PrTarget,
    view: &AnnotationView<'_>,
) -> Result<RenderedAnnotation<'target>, RenderError> {
    markdown::render(target, view)
}
