use anyhow::Context;

use crate::{cli::release::show::ResolvedRelease, grpc::GrpcClientState, state::State};

/// Cancel a release's queued work.
///
/// Every destination still queued is cancelled. A pull request preview is
/// read-only, so its running plan is stopped too. A real release that has
/// started is left running: it may be applying.
///
///   forest release cancel <intent-uuid> --reason "superseded by #3290"
#[derive(clap::Parser)]
pub struct CancelCommand {
    /// Release intent UUID. A slug or prefix needs an interactive selection.
    #[arg()]
    target: Option<String>,

    #[arg(long, short = 'o')]
    organisation: Option<String>,

    #[arg(long, short = 'p')]
    project: Option<String>,

    /// Why it was cancelled. Recorded on each cancelled destination.
    #[arg(long, short = 'r')]
    reason: Option<String>,
}

impl CancelCommand {
    pub async fn execute(&self, state: &State) -> anyhow::Result<()> {
        let ResolvedRelease {
            intent_id, project, ..
        } = super::approve::resolve(
            state,
            self.target.as_deref(),
            self.organisation.as_deref(),
            self.project.as_deref(),
        )
        .await?;

        let (cancelled, running) = state
            .grpc_client()
            .cancel_release(intent_id, self.reason.as_deref())
            .await
            .context("cancel release")?;

        eprintln!(
            "release {intent_id} of {}/{}",
            project.organisation, project.project
        );
        if cancelled.is_empty() {
            eprintln!("  nothing was queued to cancel");
        }
        for destination in &cancelled {
            eprintln!("  cancelled: {destination}");
        }
        for destination in &running {
            eprintln!("  already running, left alone: {destination}");
        }
        if cancelled.is_empty() && !running.is_empty() {
            anyhow::bail!(
                "the release has started; only queued work or a preview can be cancelled"
            );
        }
        Ok(())
    }
}
