use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobKind {
    Plan,
    Apply,
}

impl JobKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Plan => "plan",
            Self::Apply => "apply",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InterruptReason {
    LeaseExpired,
    /// The holder's replica shut down and stopped the step at the end of its
    /// drain window.
    Drained,
}

impl InterruptReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::LeaseExpired => "lease_expired",
            Self::Drained => "drained",
        }
    }

    pub fn describe(self) -> &'static str {
        match self {
            Self::LeaseExpired => "its forest-server replica stopped renewing its lease",
            Self::Drained => "its forest-server replica shut down before the step finished",
        }
    }
}

/// How the step's process (terraform) ended. A process that exited on SIGINT
/// wrote its state and released its lock; a killed one may have done neither.
/// `Unknown` when nobody watched it end, as when a lease expires.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TofuExit {
    Graceful,
    Killed,
    #[default]
    Unknown,
}

impl TofuExit {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Graceful => "graceful",
            Self::Killed => "killed",
            Self::Unknown => "unknown",
        }
    }
}

/// One attempt to run one release step. A stream holds an offer, a claim per
/// owner, at most one apply marker and one outcome (a handful of events), so
/// it has no snapshot. `error` is the masked message the release shows.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, mire::EventData)]
#[serde(tag = "type", rename_all = "snake_case")]
#[mire(entity = "forest-release-job")]
pub enum ReleaseJobEvent {
    Offered {
        organisation: String,
        release_state_id: Uuid,
        attempt: i32,
        destination_id: Uuid,
        kind: JobKind,
        at: DateTime<Utc>,
    },
    Claimed {
        owner: String,
        fence: i64,
        at: DateTime<Utc>,
    },
    ApplyStarted {
        fence: i64,
        at: DateTime<Utc>,
    },
    Released {
        owner: String,
        fence: i64,
        reason: String,
        at: DateTime<Utc>,
    },
    Succeeded {
        fence: i64,
        at: DateTime<Utc>,
    },
    Failed {
        fence: i64,
        error: String,
        at: DateTime<Utc>,
    },
    Interrupted {
        fence: i64,
        reason: InterruptReason,
        #[serde(default)]
        tofu_exit: TofuExit,
        at: DateTime<Utc>,
    },
    /// The release left the queue another way (cancelled, superseded, failed,
    /// or run by a server without jobs) while this attempt was still offered,
    /// so nobody may claim it. `release_status` is what the release was then.
    Withdrawn {
        release_status: String,
        at: DateTime<Utc>,
    },
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum JobStatus {
    #[default]
    New,
    Offered,
    Claimed,
    Succeeded,
    Failed,
    Interrupted,
    Withdrawn,
}

impl JobStatus {
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Succeeded | Self::Failed | Self::Interrupted | Self::Withdrawn
        )
    }
}

#[derive(Debug, Default)]
pub struct ReleaseJob {
    pub status: JobStatus,
    pub owner: Option<String>,
    pub fence: Option<i64>,
    pub apply_started: bool,
}

impl mire::Aggregate for ReleaseJob {
    type Event = ReleaseJobEvent;

    fn stream_category() -> &'static str {
        "forest-release-job"
    }

    fn apply(&mut self, event: &ReleaseJobEvent) {
        match event {
            ReleaseJobEvent::Offered { .. } => self.status = JobStatus::Offered,
            ReleaseJobEvent::Claimed { owner, fence, .. } => {
                self.status = JobStatus::Claimed;
                self.owner = Some(owner.clone());
                self.fence = Some(*fence);
            }
            ReleaseJobEvent::ApplyStarted { .. } => self.apply_started = true,
            ReleaseJobEvent::Released { .. } => {
                self.status = JobStatus::Offered;
                self.owner = None;
            }
            ReleaseJobEvent::Succeeded { .. } => self.status = JobStatus::Succeeded,
            ReleaseJobEvent::Failed { .. } => self.status = JobStatus::Failed,
            ReleaseJobEvent::Interrupted { .. } => self.status = JobStatus::Interrupted,
            ReleaseJobEvent::Withdrawn { .. } => self.status = JobStatus::Withdrawn,
        }
    }
}

pub fn job_id(release_state_id: Uuid, attempt: i32) -> String {
    format!("{release_state_id}/{attempt}")
}

pub fn parse_job_id(id: &str) -> Option<(Uuid, i32)> {
    let (release, attempt) = id.split_once('/')?;
    Some((Uuid::parse_str(release).ok()?, attempt.parse().ok()?))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Succeeded,
    Failed,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ReleaseJobError {
    #[error("the job was never offered")]
    NotOffered,
    #[error("the job is already claimed by {0}")]
    AlreadyClaimed(String),
    #[error("the job is not claimed")]
    NotClaimed,
    #[error("fence {presented} is not the job's current fence")]
    StaleFence { presented: i64 },
    #[error("the job has already ended")]
    Ended,
}

pub enum ReleaseJobCommand {
    Offer {
        organisation: String,
        release_state_id: Uuid,
        attempt: i32,
        destination_id: Uuid,
        kind: JobKind,
        at: DateTime<Utc>,
    },
    /// `fence` must be the stream version the `Claimed` event lands at.
    Claim {
        owner: String,
        fence: i64,
        at: DateTime<Utc>,
    },
    StartApply {
        fence: i64,
        at: DateTime<Utc>,
    },
    Release {
        fence: i64,
        reason: String,
        at: DateTime<Utc>,
    },
    Complete {
        fence: i64,
        outcome: Outcome,
        error: Option<String>,
        at: DateTime<Utc>,
    },
    /// The caller has already established, by database time, that the lease
    /// of `fence` ran out.
    Expire {
        fence: i64,
        reason: InterruptReason,
        at: DateTime<Utc>,
    },
    Interrupt {
        fence: i64,
        reason: InterruptReason,
        tofu_exit: TofuExit,
        at: DateTime<Utc>,
    },
    /// The caller has read that the release is no longer `QUEUED`. Only an
    /// offered job is withdrawn: a claimed one belongs to its holder, whose
    /// completion or expiry ends it.
    Withdraw {
        release_status: String,
        at: DateTime<Utc>,
    },
}

impl ReleaseJob {
    fn holding(&self, fence: i64) -> Result<(), ReleaseJobError> {
        match self.status {
            JobStatus::New => Err(ReleaseJobError::NotOffered),
            JobStatus::Offered => Err(ReleaseJobError::NotClaimed),
            JobStatus::Claimed if self.fence == Some(fence) => Ok(()),
            JobStatus::Claimed => Err(ReleaseJobError::StaleFence { presented: fence }),
            _ => Err(ReleaseJobError::Ended),
        }
    }
}

impl mire::Command for ReleaseJobCommand {
    type Aggregate = ReleaseJob;
    type Error = ReleaseJobError;
    type Events = Vec<ReleaseJobEvent>;

    fn handle(self, job: &ReleaseJob) -> Result<Self::Events, Self::Error> {
        match self {
            ReleaseJobCommand::Offer {
                organisation,
                release_state_id,
                attempt,
                destination_id,
                kind,
                at,
            } => match job.status {
                JobStatus::New => Ok(vec![ReleaseJobEvent::Offered {
                    organisation,
                    release_state_id,
                    attempt,
                    destination_id,
                    kind,
                    at,
                }]),
                _ => Ok(vec![]),
            },
            ReleaseJobCommand::Claim { owner, fence, at } => match job.status {
                JobStatus::New => Err(ReleaseJobError::NotOffered),
                JobStatus::Offered => Ok(vec![ReleaseJobEvent::Claimed { owner, fence, at }]),
                JobStatus::Claimed
                    if job.owner.as_deref() == Some(owner.as_str()) && job.fence == Some(fence) =>
                {
                    Ok(vec![])
                }
                JobStatus::Claimed => Err(ReleaseJobError::AlreadyClaimed(
                    job.owner.clone().unwrap_or_default(),
                )),
                _ => Err(ReleaseJobError::Ended),
            },
            ReleaseJobCommand::StartApply { fence, at } => {
                job.holding(fence)?;
                if job.apply_started {
                    return Ok(vec![]);
                }
                Ok(vec![ReleaseJobEvent::ApplyStarted { fence, at }])
            }
            ReleaseJobCommand::Release { fence, reason, at } => {
                if job.status == JobStatus::Offered {
                    return Ok(vec![]);
                }
                job.holding(fence)?;
                Ok(vec![ReleaseJobEvent::Released {
                    owner: job.owner.clone().unwrap_or_default(),
                    fence,
                    reason,
                    at,
                }])
            }
            ReleaseJobCommand::Complete {
                fence,
                outcome,
                error,
                at,
            } => {
                let already = match outcome {
                    Outcome::Succeeded => JobStatus::Succeeded,
                    Outcome::Failed => JobStatus::Failed,
                };
                if job.status == already && job.fence == Some(fence) {
                    return Ok(vec![]);
                }
                job.holding(fence)?;
                Ok(vec![match outcome {
                    Outcome::Succeeded => ReleaseJobEvent::Succeeded { fence, at },
                    Outcome::Failed => ReleaseJobEvent::Failed {
                        fence,
                        error: error.unwrap_or_default(),
                        at,
                    },
                }])
            }
            ReleaseJobCommand::Expire { fence, reason, at } => {
                if job.status.is_terminal() {
                    return Ok(vec![]);
                }
                job.holding(fence)?;
                Ok(vec![ReleaseJobEvent::Interrupted {
                    fence,
                    reason,
                    tofu_exit: TofuExit::Unknown,
                    at,
                }])
            }
            ReleaseJobCommand::Interrupt {
                fence,
                reason,
                tofu_exit,
                at,
            } => {
                if job.status == JobStatus::Interrupted && job.fence == Some(fence) {
                    return Ok(vec![]);
                }
                job.holding(fence)?;
                Ok(vec![ReleaseJobEvent::Interrupted {
                    fence,
                    reason,
                    tofu_exit,
                    at,
                }])
            }
            ReleaseJobCommand::Withdraw { release_status, at } => match job.status {
                JobStatus::Offered => Ok(vec![ReleaseJobEvent::Withdrawn { release_status, at }]),
                _ => Ok(vec![]),
            },
        }
    }
}

/// Every job of one release_state counts, whatever its kind.
pub const MAX_ATTEMPTS: i32 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Interruption {
    pub kind: JobKind,
    pub attempt: i32,
    pub reason: InterruptReason,
    pub tofu_exit: TofuExit,
    pub apply_started: bool,
    pub prior_apply_started: bool,
}

/// What the next attempt does. The attempt itself works it out again from
/// the jobs before it (see `prior_apply_started`); this names it for the
/// release's events and for tests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RetryMode {
    /// Plan again; plans have no side effects.
    Replan,
    /// Run the step as its first attempt did: apply the saved plan if there is
    /// one, which nothing has touched because apply never started.
    Rerun,
    /// Apply had started, so re-plan only. An empty plan means the apply
    /// landed; anything left fails the release for a human to review.
    Verify,
}

impl RetryMode {
    pub fn describe(self) -> &'static str {
        match self {
            Self::Replan => "plans again",
            Self::Rerun => "runs the step again",
            Self::Verify => "re-plans to check what the interrupted apply left",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RetryDecision {
    Retry { attempt: i32, mode: RetryMode },
    GiveUp { message: String },
}

impl Interruption {
    pub fn describe(&self) -> String {
        format!(
            "{} step: {} (terraform exit: {})",
            self.kind.as_str(),
            self.reason.describe(),
            self.tofu_exit.as_str()
        )
    }
}

/// At most [`MAX_ATTEMPTS`] jobs per release_state, and at most one more
/// after any job that recorded `ApplyStarted`. `tofu_exit` is recorded but
/// does not change the decision: a non-empty re-plan fails either way.
pub fn decide_retry(interruption: &Interruption) -> RetryDecision {
    let give_up = |why: &str| RetryDecision::GiveUp {
        message: format!(
            "interrupted {} times; last: {}{why}",
            interruption.attempt,
            interruption.describe()
        ),
    };
    if interruption.prior_apply_started {
        return give_up(
            "; an earlier attempt had started applying, and it is retried only once after that",
        );
    }
    if interruption.attempt >= MAX_ATTEMPTS {
        return give_up("");
    }
    let mode = match (interruption.kind, interruption.apply_started) {
        (JobKind::Plan, _) => RetryMode::Replan,
        (JobKind::Apply, false) => RetryMode::Rerun,
        (JobKind::Apply, true) => RetryMode::Verify,
    };
    RetryDecision::Retry {
        attempt: interruption.attempt + 1,
        mode,
    }
}

#[cfg(test)]
#[path = "release_job_tests.rs"]
mod tests;
