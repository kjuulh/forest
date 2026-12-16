//! Plan-only core for a dedicated HubSpot worker, not a release runner.
//! Call only in a dedicated task with no ambient/backend/deploy identity and
//! restricted egress. The task must authenticate the operator attestation and
//! independently verify the credential's exact reference, version and read-only
//! scope before constructing these inputs. This core does not establish trust.
//!
//! One preview per disposable task is required. The task must mount its own
//! quota-limited `/dev/shm` and have an external hard deadline that terminates
//! all its processes. The caller must wait for infrastructure-confirmed task
//! termination before accepting the summary. Local limits cap each supplied
//! source file (256 KiB), snapshot (16 MiB), credential (4 KiB), version report
//! (4 KiB) and plan JSON (32 MiB). Each child inherits a 64 MiB per-file limit,
//! not a total storage limit. The 120-second local budget bounds waits for
//! commands, not synchronous I/O, teardown, or a process that leaves its group.

use std::{collections::BTreeMap, path::Path, sync::Arc, time::Duration};

use chrono::{DateTime, Utc};
use forest_plan_summary::{PublicPlanSummary, summarize_plan};
use semver::Version;
use tokio::time::{Instant, timeout_at};

use super::{CATALOG, OpenTofu, digest, worker};

pub use forest_hubspot_pr_source::ROOT_FILES;

pub const READER_SECRET: &str = "forest-hubspot-hubspot-plan";
pub const READER_VERSION: i64 = 1;
pub const MAX_FILE_BYTES: usize = 256 * 1024;
// Same hard cap as the state-store snapshot read.
pub const MAX_STATE_BYTES: usize = 16 * 1024 * 1024;
const MAX_SHOW_BYTES: u64 = 32 * 1024 * 1024;
const MAX_CHILD_FILE_BYTES: u64 = 64 * 1024 * 1024;
const MAX_PROBE_BYTES: u64 = 4 * 1024;
const MAX_PROBE_RUNTIME: Duration = Duration::from_secs(2);
const MAX_RUNTIME: Duration = Duration::from_secs(120);
const CREDENTIAL_FILE: &str = "inputs/hubspot.tfvars.json";

pub struct Attestation<'a> {
    pub files_sha256: &'a BTreeMap<&'a str, String>,
    pub state_id: &'a str,
    pub state_sha256: &'a str,
    pub engine_version: &'a str,
    pub engine_sha256: &'a str,
    pub credential_version: i64,
    pub expires_at: DateTime<Utc>,
}

pub struct Snapshot<'a> {
    pub state_id: &'a str,
    pub bytes: &'a [u8],
}

/// Private plan-only operand resolved by the task, never from a PR or argv.
pub struct ReadOnlyCredential<'a> {
    pub version: i64,
    pub value: &'a str,
}

/// Fixed categories only: no sources, paths, command output, or input values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum PlanError {
    #[error("preview clearance expired or timed out")]
    Expired,
    #[error("invalid preview source")]
    InvalidSource,
    #[error("invalid preview snapshot")]
    InvalidSnapshot,
    #[error("invalid preview engine pin")]
    InvalidEngine,
    #[error("invalid preview credential")]
    InvalidCredential,
    #[error("preview workspace unavailable")]
    Workspace,
    #[error("preview teardown could not be confirmed")]
    TeardownFailed,
    #[error("preview init failed")]
    InitFailed,
    #[error("preview plan failed")]
    PlanFailed,
    #[error("preview inspection failed")]
    ShowFailed,
    #[error("preview summary unavailable")]
    InvalidSummary,
}

pub async fn run(
    attestation: &Attestation<'_>,
    files: &BTreeMap<&str, String>,
    snapshot: Snapshot<'_>,
    credential: ReadOnlyCredential<'_>,
    address_key: &[u8; 32],
) -> Result<PublicPlanSummary, PlanError> {
    let deadline = Instant::now()
        + (attestation.expires_at - Utc::now())
            .to_std()
            .map_err(|_| PlanError::Expired)?
            .min(MAX_RUNTIME);
    check_deadline(attestation, deadline)?;
    let version = validate(attestation, files, &snapshot, &credential)?;
    if !cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        return Err(PlanError::InvalidEngine);
    }
    let sha256 = attestation.engine_sha256.to_owned();
    let engine = timeout_at(
        deadline,
        tokio::task::spawn_blocking(move || {
            worker::check_worker()?;
            OpenTofu::verify_catalog(Path::new(CATALOG), &version, Some(&sha256))
        }),
    )
    .await
    .map_err(|_| PlanError::Expired)?
    .map_err(|_| PlanError::InvalidEngine)?
    .map_err(|_| PlanError::InvalidEngine)?;
    check_deadline(attestation, deadline)?;
    let work = worker::workspace().map_err(|_| PlanError::Workspace)?;
    let execution = Execution {
        engine: engine.executable(),
        work,
        deadline,
    };
    run_private(
        execution,
        attestation,
        files,
        snapshot.bytes,
        credential.value,
        address_key,
    )
    .await
}

fn validate(
    attestation: &Attestation<'_>,
    files: &BTreeMap<&str, String>,
    snapshot: &Snapshot<'_>,
    credential: &ReadOnlyCredential<'_>,
) -> Result<Version, PlanError> {
    if files.len() != ROOT_FILES.len()
        || attestation.files_sha256.len() != ROOT_FILES.len()
        || ROOT_FILES.iter().any(|name| {
            !files.get(name).is_some_and(|text| {
                text.len() <= MAX_FILE_BYTES
                    && attestation
                        .files_sha256
                        .get(name)
                        .is_some_and(|hash| hash.as_str() == digest(text.as_bytes()))
            })
        })
    {
        return Err(PlanError::InvalidSource);
    }
    if attestation.state_id.is_empty()
        || attestation.state_id.len() > 512
        || snapshot.state_id != attestation.state_id
        || snapshot.bytes.is_empty()
        || snapshot.bytes.len() > MAX_STATE_BYTES
        || attestation.state_sha256 != digest(snapshot.bytes)
    {
        return Err(PlanError::InvalidSnapshot);
    }
    if credential.version != attestation.credential_version
        || credential.version <= 0
        || credential.value.len() > 4096
        || credential.value.trim().is_empty()
    {
        return Err(PlanError::InvalidCredential);
    }
    if attestation.engine_sha256.len() != 64
        || !attestation
            .engine_sha256
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        || attestation.engine_version.len() > 64
    {
        return Err(PlanError::InvalidEngine);
    }
    Version::parse(attestation.engine_version)
        .ok()
        .filter(|v| v.pre.is_empty() && v.build.is_empty())
        .ok_or(PlanError::InvalidEngine)
}

fn check_deadline(attestation: &Attestation<'_>, deadline: Instant) -> Result<(), PlanError> {
    if Instant::now() >= deadline || Utc::now() >= attestation.expires_at {
        return Err(PlanError::Expired);
    }
    Ok(())
}

struct Execution<'a> {
    engine: &'a Path,
    work: Arc<worker::Workspace>,
    deadline: Instant,
}

impl Execution<'_> {
    fn command(&self) -> tokio::process::Command {
        self.work
            .command_with_file_limit(self.engine, Some(MAX_CHILD_FILE_BYTES))
    }

    async fn probe_engine(&self, version: &str) -> Result<(), PlanError> {
        let mut probe = self.command();
        probe
            .current_dir(self.work.path().join("home"))
            .arg("version");
        let probe_by = self.deadline.min(Instant::now() + MAX_PROBE_RUNTIME);
        let output = timeout_at(probe_by, worker::bounded_output(probe, MAX_PROBE_BYTES))
            .await
            .map_err(|_| PlanError::InvalidEngine)?
            .map_err(|_| PlanError::InvalidEngine)?;
        OpenTofu::reports_version(&output, version)
            .then_some(())
            .ok_or(PlanError::InvalidEngine)
    }
}

async fn run_private(
    execution: Execution<'_>,
    attestation: &Attestation<'_>,
    files: &BTreeMap<&str, String>,
    state: &[u8],
    credential: &str,
    address_key: &[u8; 32],
) -> Result<PublicPlanSummary, PlanError> {
    let output = run_phases(&execution, attestation, files, state, credential).await;
    // Confirm separation even on a phase error; Drop uses the same guardian
    // path on cancellation. A teardown failure overrides any phase result.
    Arc::try_unwrap(execution.work)
        .map_err(|_| PlanError::TeardownFailed)?
        .close()
        .map_err(|_| PlanError::TeardownFailed)?;
    let summary = reduce(&output?, attestation.engine_version, address_key)?;
    check_deadline(attestation, execution.deadline)?;
    Ok(summary)
}

async fn run_phases(
    execution: &Execution<'_>,
    attestation: &Attestation<'_>,
    files: &BTreeMap<&str, String>,
    state: &[u8],
    credential: &str,
) -> Result<Vec<u8>, PlanError> {
    let deadline = execution.deadline;
    let root = execution.work.path();
    worker::stage_moduleless_root(
        &root.join("source"),
        files.iter().map(|(name, text)| (*name, text.as_str())),
    )
    .map_err(|_| PlanError::InvalidSource)?;
    worker::configure_providers(root, Path::new(worker::PROVIDERS))
        .map_err(|_| PlanError::InvalidSource)?;
    check_deadline(attestation, deadline)?;
    // The pinned program must identify itself before receiving the snapshot
    // or credential, in a directory with no candidate configuration.
    execution.probe_engine(attestation.engine_version).await?;
    check_deadline(attestation, deadline)?;
    worker::private_file(&root.join("terraform.tfstate"), state)
        .map_err(|_| PlanError::Workspace)?;
    let check_inputs = || {
        worker::check_inputs(
            root,
            attestation.state_sha256,
            &attestation.files_sha256[".terraform.lock.hcl"],
        )
        .map_err(|_| PlanError::InvalidSnapshot)?;
        check_deadline(attestation, deadline)
    };

    check_deadline(attestation, deadline)?;
    let mut init = execution.command();
    init.args([
        "init",
        "-input=false",
        "-lock=false",
        "-lockfile=readonly",
        "-get=false",
    ]);
    run_phase(init, deadline, PlanError::InitFailed).await?;
    check_inputs()?;

    #[derive(serde::Serialize)]
    struct Inputs<'a> {
        hubspot_access_token: &'a str,
    }
    let inputs = serde_json::to_vec(&Inputs {
        hubspot_access_token: credential,
    })
    .map_err(|_| PlanError::InvalidCredential)?;
    let credential_path = root.join(CREDENTIAL_FILE);
    worker::private_file(&credential_path, &inputs).map_err(|_| PlanError::Workspace)?;
    drop(inputs);
    check_deadline(attestation, deadline)?;
    let mut plan = execution.command();
    plan.args([
        "plan",
        "-input=false",
        "-refresh=true",
        "-lock=false",
        "-var-file=../inputs/hubspot.tfvars.json",
        "-out=../review.tfplan",
    ]);
    run_phase(plan, deadline, PlanError::PlanFailed).await?;
    check_inputs()?;

    // No credential operand is passed to show. The private file stays until
    // the guardian has stopped and separated the entire group.
    let mut show = execution.command();
    show.args(["show", "-json", "../review.tfplan"]);
    let output = timeout_at(deadline, worker::bounded_output(show, MAX_SHOW_BYTES))
        .await
        .map_err(|_| PlanError::Expired)?
        .map_err(|_| PlanError::ShowFailed)?;
    check_inputs()?;
    Ok(output)
}

async fn run_phase(
    mut command: tokio::process::Command,
    deadline: Instant,
    failure: PlanError,
) -> Result<(), PlanError> {
    let status = timeout_at(deadline, command.status())
        .await
        .map_err(|_| PlanError::Expired)?
        .map_err(|_| failure)?;
    status.success().then_some(()).ok_or(failure)
}

/// Stage an already validated HubSpot root in a private temporary directory
/// with its inert backend rewritten to the local snapshot. The existing
/// server worker uses this after replacing its own destination secret with
/// the approved read-only plan grant.
pub fn stage_plan_root(
    root: &std::path::Path,
    files: &BTreeMap<&'static str, String>,
) -> Result<(), PlanError> {
    super::worker::stage_moduleless_root(
        root,
        files.iter().map(|(name, text)| (*name, text.as_str())),
    )
    .map_err(|_| PlanError::InvalidSource)
}

fn reduce(
    output: &[u8],
    version: &str,
    address_key: &[u8; 32],
) -> Result<PublicPlanSummary, PlanError> {
    let plan: serde_json::Value =
        serde_json::from_slice(output).map_err(|_| PlanError::InvalidSummary)?;
    if plan.get("terraform_version").and_then(|v| v.as_str()) != Some(version) {
        return Err(PlanError::InvalidSummary);
    }
    summarize_plan(&plan, address_key, &BTreeMap::new()).map_err(|_| PlanError::InvalidSummary)
}

#[cfg(test)]
mod tests;
