//! The controller owns admission and the bound source reader. Only `WorkerJob`
//! and its private capability cross the worker boundary. No release or state
//! writer is reachable from either handle.

use std::{collections::BTreeMap, sync::Arc, time::Duration};

use chrono::{DateTime, Utc};
pub use forest_hubspot_pr_source::{INSTALLATION, PR, REPOSITORY, Revision, Root, Source};
use forest_infrastructure::ports::terraform::reader::hubspot;
use forest_persistence::native_route::hubspot_state::{self, Pin, Snapshot};
use forest_plan_summary::{PublicPlanSummary, read_opaque_worker_summary};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use subtle::ConstantTimeEq;
use tokio::{
    sync::Mutex,
    time::{Instant, timeout_at},
};
use uuid::Uuid;
use zeroize::Zeroizing;

pub const ENGINE_VERSION: &str = "1.13.11";
const JOB_TTL: Duration = Duration::from_secs(180);

/// Private controller approval, never constructed from a webhook or worker
/// request. The state pin is the approved version and digest, not a selector
/// to resolve again after the plan. The engine digest is from the trusted mirror.
pub struct Approval {
    pub revision: Revision,
    pub state: Pin,
    pub engine_sha256: [u8; 32],
    pub address_key: Zeroizing<[u8; 32]>,
}

pub struct Request {
    pub installation: u64,
    pub repository: u64,
    pub number: u64,
    pub revision: Revision,
    pub state: Pin,
}

/// Trusted Forest secret-store adapter; cannot be parameterized with another
/// reference, version or destination by a request.
#[async_trait::async_trait]
pub trait Reader: Send + Sync {
    async fn read(&self, job_id: Uuid) -> Result<Zeroizing<String>, Error>;
    async fn check(&self) -> Result<(), Error>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("preview request not approved")]
    NotApproved,
    #[error("preview source superseded")]
    StaleSource,
    #[error("preview source unavailable")]
    SourceUnavailable,
    #[error("preview snapshot superseded or unavailable")]
    StaleState,
    #[error("preview state store unavailable")]
    StateUnavailable,
    #[error("approved preview reader unavailable")]
    ReaderUnavailable,
    #[error("preview job expired")]
    Expired,
    #[error("invalid preview capability")]
    Unauthorized,
    #[error("preview job step already used or out of order")]
    WrongStep,
    #[error("invalid preview worker summary")]
    InvalidSummary,
    #[error("successful stop for the assigned preview task not confirmed")]
    UnconfirmedStop,
}

/// Authorizes at most one admission in this controller invocation, including
/// under overlapping requests. A restarted controller cannot recover an old
/// grant or result; starting another job requires another operator invocation.
pub struct Admission {
    approval: Option<Approval>,
    pool: PgPool,
    source: Arc<dyn Source>,
    reader: Arc<dyn Reader>,
}

impl Admission {
    pub fn new(
        approval: Approval,
        pool: PgPool,
        source: Arc<dyn Source>,
        reader: Arc<dyn Reader>,
    ) -> Self {
        Self {
            approval: Some(approval),
            pool,
            source,
            reader,
        }
    }

    pub async fn admit(
        &mut self,
        req: Request,
    ) -> Result<(ControllerJob, WorkerJob, Capability), Error> {
        let approval = self.approval.as_ref().ok_or(Error::WrongStep)?;
        if (req.installation, req.repository, req.number) != (INSTALLATION, REPOSITORY, PR)
            || req.revision != approval.revision
            || req.state != approval.state
        {
            return Err(Error::NotApproved);
        }
        let deadline = Instant::now() + JOB_TTL;
        let expires_at = Utc::now() + JOB_TTL;
        let files = timeout_at(deadline, async {
            check_state(&self.pool, &req.state).await?;
            self.reader.check().await?;
            source(&*self.source, req.revision).await
        })
        .await
        .map_err(|_| Error::Expired)??;
        let capability = Capability {
            job_id: Uuid::now_v7(),
            key: Zeroizing::new(rand::random()),
        };
        let ctx = Arc::new(Job {
            approval: self.approval.take().expect("approval checked above"),
            pool: self.pool.clone(),
            source: self.source.clone(),
            reader: self.reader.clone(),
            deadline,
            expires_at,
            id: capability.job_id,
            capability_hash: Sha256::digest(capability.key.as_ref()).into(),
            phase: Mutex::new(Phase::Ready(files)),
        });
        Ok((ControllerJob(ctx.clone()), WorkerJob(ctx), capability))
    }
}

/// This value goes only to the assigned one-job worker over the private
/// transport. The server stores its digest, never the clear bearer.
pub struct Capability {
    pub job_id: Uuid,
    pub key: Zeroizing<[u8; 32]>,
}

#[derive(Clone)]
pub struct WorkerJob(Arc<Job>);
pub struct ControllerJob(Arc<Job>);

struct Job {
    approval: Approval,
    pool: PgPool,
    source: Arc<dyn Source>,
    reader: Arc<dyn Reader>,
    id: Uuid,
    capability_hash: [u8; 32],
    expires_at: DateTime<Utc>,
    deadline: Instant,
    phase: Mutex<Phase>,
}

enum Phase {
    Ready(Root),
    Fetching,
    Fetched,
    Completing,
    Done(Option<PublicPlanSummary>),
}

/// Private delivery, not a public DTO, event, or loggable payload.
pub struct Inputs {
    pub files: Root,
    pub snapshot: Snapshot,
    pub credential: Zeroizing<String>,
    pub address_key: Zeroizing<[u8; 32]>,
    pub files_sha256: BTreeMap<&'static str, String>,
    pub state_sha256: String,
    pub engine_sha256: String,
    pub expires_at: DateTime<Utc>,
}

impl Inputs {
    pub fn attestation(&self) -> hubspot::Attestation<'_> {
        hubspot::Attestation {
            files_sha256: &self.files_sha256,
            state_id: self.snapshot.state_id(),
            state_sha256: &self.state_sha256,
            engine_version: ENGINE_VERSION,
            engine_sha256: &self.engine_sha256,
            credential_version: hubspot::READER_VERSION,
            expires_at: self.expires_at,
        }
    }
}

impl WorkerJob {
    /// A valid fetch attempt consumes the fetch even if cancelled or failed.
    /// No state or credential is read on a failed authentication or replay.
    pub async fn fetch(&self, capability: &Capability) -> Result<Inputs, Error> {
        let job = &self.0;
        job.authenticate(capability)?;
        let files = {
            let mut phase = job.phase.lock().await;
            job.live()?;
            let Phase::Ready(files) = &mut *phase else {
                return Err(Error::WrongStep);
            };
            let files = std::mem::take(files);
            *phase = Phase::Fetching;
            files
        };
        timeout_at(job.deadline, async {
            job.check_source().await?;
            let snapshot = hubspot_state::read_pilot_snapshot(&job.pool, &job.approval.state)
                .await
                .map_err(|_| Error::StateUnavailable)?
                .filter(|s| {
                    !s.as_bytes().is_empty() && s.as_bytes().len() <= hubspot::MAX_STATE_BYTES
                })
                .ok_or(Error::StaleState)?;
            let credential = job.reader.read(job.id).await?;
            if credential.len() > 4096 || credential.trim().is_empty() {
                return Err(Error::ReaderUnavailable);
            }
            job.check_source().await?;
            job.reader.check().await?;
            check_state(&job.pool, &job.approval.state).await?;
            let mut phase = job.phase.lock().await;
            job.live()?;
            if !matches!(*phase, Phase::Fetching) {
                return Err(Error::WrongStep);
            }
            *phase = Phase::Fetched;
            Ok(Inputs {
                files_sha256: fingerprints(&files),
                files,
                snapshot,
                credential,
                address_key: job.approval.address_key.clone(),
                state_sha256: hex(&job.approval.state.sha256),
                engine_sha256: hex(&job.approval.engine_sha256),
                expires_at: job.expires_at,
            })
        })
        .await
        .map_err(|_| Error::Expired)?
    }

    /// Records at most one authenticated, bounded *candidate* result. This
    /// method never publishes and accepts no status text or diagnostic payload.
    pub async fn complete(&self, capability: &Capability, summary: &[u8]) -> Result<(), Error> {
        let job = &self.0;
        job.authenticate(capability)?;
        {
            let mut phase = job.phase.lock().await;
            job.live()?;
            if !matches!(*phase, Phase::Fetched) {
                return Err(Error::WrongStep);
            }
            *phase = Phase::Completing;
        }
        let summary = read_opaque_worker_summary(summary).map_err(|_| Error::InvalidSummary)?;
        timeout_at(job.deadline, async {
            job.check_current().await?;
            let mut phase = job.phase.lock().await;
            job.live()?;
            if !matches!(*phase, Phase::Completing) {
                return Err(Error::WrongStep);
            }
            *phase = Phase::Done(Some(summary));
            Ok(())
        })
        .await
        .map_err(|_| Error::Expired)?
    }
}

/// Trusted launcher evidence, not a worker-supplied field. The launcher
/// correlates the infrastructure task identity it assigned to this job and
/// observes successful termination before constructing a receipt.
pub struct StopReceipt {
    pub job_id: Uuid,
    pub success: bool,
}

impl ControllerJob {
    /// Dropping this handle discards publication authority. Source, state and
    /// grant checks are point-in-time fences, not leases.
    pub async fn finish(self, stop: StopReceipt) -> Result<PublicPlanSummary, Error> {
        let job = &self.0;
        if !stop.success || stop.job_id != job.id {
            return Err(Error::UnconfirmedStop);
        }
        timeout_at(job.deadline, async {
            let summary = {
                let mut phase = job.phase.lock().await;
                job.live()?;
                let Phase::Done(Some(summary)) = std::mem::replace(&mut *phase, Phase::Done(None))
                else {
                    return Err(Error::WrongStep);
                };
                summary
            };
            job.check_current().await?;
            job.live()?;
            Ok(summary)
        })
        .await
        .map_err(|_| Error::Expired)?
    }
}

impl Job {
    fn live(&self) -> Result<(), Error> {
        if Instant::now() >= self.deadline || Utc::now() >= self.expires_at {
            return Err(Error::Expired);
        }
        Ok(())
    }

    fn authenticate(&self, capability: &Capability) -> Result<(), Error> {
        let supplied: [u8; 32] = Sha256::digest(capability.key.as_ref()).into();
        if self.id != capability.job_id || !bool::from(self.capability_hash.ct_eq(&supplied)) {
            return Err(Error::Unauthorized);
        }
        self.live()
    }

    async fn check_source(&self) -> Result<(), Error> {
        match self.source.is_current(self.approval.revision).await {
            Ok(true) => Ok(()),
            Ok(false) => Err(Error::StaleSource),
            Err(_) => Err(Error::SourceUnavailable),
        }
    }

    async fn check_current(&self) -> Result<(), Error> {
        self.check_source().await?;
        self.reader.check().await?;
        check_state(&self.pool, &self.approval.state).await
    }
}

async fn source(source: &dyn Source, revision: Revision) -> Result<Root, Error> {
    let files = source
        .read(revision)
        .await
        .map_err(|_| Error::SourceUnavailable)?
        .ok_or(Error::StaleSource)?;
    if files.len() != hubspot::ROOT_FILES.len()
        || !hubspot::ROOT_FILES.iter().all(|name| {
            files
                .get(name)
                .is_some_and(|text| text.len() <= hubspot::MAX_FILE_BYTES)
        })
    {
        return Err(Error::SourceUnavailable);
    }
    Ok(files)
}

async fn check_state(pool: &PgPool, pin: &Pin) -> Result<(), Error> {
    match hubspot_state::is_pilot_current(pool, pin).await {
        Ok(true) => Ok(()),
        Ok(false) => Err(Error::StaleState),
        Err(_) => Err(Error::StateUnavailable),
    }
}

fn fingerprints(files: &Root) -> BTreeMap<&'static str, String> {
    files
        .iter()
        .map(|(&path, text)| (path, format!("{:x}", Sha256::digest(text))))
        .collect()
}

fn hex(bytes: &[u8; 32]) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(64);
    for byte in bytes {
        write!(out, "{byte:02x}").expect("writing to String is infallible");
    }
    out
}

#[cfg(test)]
mod tests;
