use std::{
    fmt,
    future::Future,
    panic::AssertUnwindSafe,
    pin::Pin,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use forest_lifecycle::{Admission, Lifecycle, NoLifecycle};

use crate::domains::release_job::TofuExit;
use futures::FutureExt;

use notmad::{Component, ComponentInfo, Mad, MadError, PreStop, Stage};
use tokio::{sync::watch, time::Instant};
use tokio_util::{sync::CancellationToken, task::TaskTracker};

pub const DEFAULT_DRAIN_TIMEOUT: Duration = Duration::from_secs(20 * 60);
pub const INTERRUPT_GRACE: Duration = Duration::from_secs(15);
pub const HANDOVER_GRACE: Duration = Duration::from_secs(5);
pub const EXIT_MARGIN: Duration = Duration::from_secs(5);
pub const AT_SIGTERM_GRACE: Duration = Duration::from_secs(30);
/// Left unused of a lifecycle's stop budget, for SIGTERM delivery and teardown.
pub const STOP_BUDGET_SLACK: Duration = Duration::from_secs(10);
/// Must stay below [`STOP_BUDGET_SLACK`], or the deadline passes the stop
/// budget. Holds only while the stop budget leaves a drain window (at least
/// 35 s); below that `shutdown_budget()` itself does not fit.
pub const DEADLINE_SLACK: Duration = Duration::from_secs(5);

pub const INTERRUPTED: &str = "interrupted by forest-server shutdown";

/// A release step stopped by its replica rather than by its own failure.
/// Classified by type, never by message: a terraform error that happens to
/// say "interrupted" is an ordinary failure.
#[derive(Debug)]
pub struct Interrupted {
    pub tofu_exit: TofuExit,
    detail: Option<String>,
}

impl Interrupted {
    fn new(tofu_exit: TofuExit, detail: impl Into<String>) -> Self {
        Self {
            tofu_exit,
            detail: Some(detail.into()),
        }
    }
}

impl fmt::Display for Interrupted {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.detail {
            Some(detail) => write!(f, "{INTERRUPTED}: {detail}"),
            None => f.write_str(INTERRUPTED),
        }
    }
}

impl std::error::Error for Interrupted {}

pub fn interruption(e: &anyhow::Error) -> Option<TofuExit> {
    e.chain()
        .find_map(|cause| cause.downcast_ref::<Interrupted>())
        .map(|interrupted| interrupted.tofu_exit)
}

tokio::task_local! {
    static INTERRUPT: CancellationToken;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DrainOutcome {
    Finished,
    Interrupted,
    HandedOver,
    Stuck,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Closed {
    Draining,
    Stopping,
    Paused,
}

impl fmt::Display for Closed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Closed::Draining => "draining for shutdown",
            Closed::Stopping => "the platform is stopping this process",
            Closed::Paused => "the platform paused claiming",
        })
    }
}

#[derive(Debug)]
pub enum Refusal {
    Closed(Closed),
    Lifecycle(anyhow::Error),
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Refusal::Closed(closed) => closed.fmt(f),
            Refusal::Lifecycle(e) => write!(f, "the lifecycle refused the claim: {e:#}"),
        }
    }
}

pub struct ClaimGuard {
    inner: Arc<Inner>,
}

pub struct TrackedClaim {
    _claim: ClaimGuard,
    _token: tokio_util::task::task_tracker::TaskTrackerToken,
}

impl Drop for ClaimGuard {
    fn drop(&mut self) {
        self.inner.claims.send_modify(|held| *held -= 1);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Signalled {
    Idle,
    Busy,
    /// A signal failed after it may have reached the platform.
    Unknown,
}

#[derive(Clone)]
pub struct ReleaseDrain {
    inner: Arc<Inner>,
}

struct Inner {
    timeout: Duration,
    interrupt_grace: Duration,
    handover_grace: Duration,
    draining: CancellationToken,
    draining_since: OnceLock<Instant>,
    interrupt: CancellationToken,
    abandon: CancellationToken,
    drained: CancellationToken,
    stopped_every_release: AtomicBool,
    tracker: TaskTracker,
    stopping: AtomicBool,
    paused: AtomicBool,
    claims: watch::Sender<usize>,
    lifecycle: Arc<dyn Lifecycle>,
    busy: tokio::sync::Mutex<Signalled>,
}

impl ReleaseDrain {
    pub fn new(timeout: Duration) -> Self {
        Self::with_graces(timeout, INTERRUPT_GRACE, HANDOVER_GRACE)
    }

    pub fn with_graces(
        timeout: Duration,
        interrupt_grace: Duration,
        handover_grace: Duration,
    ) -> Self {
        Self::with_lifecycle(
            timeout,
            interrupt_grace,
            handover_grace,
            Arc::new(NoLifecycle::default()),
        )
    }

    pub fn with_lifecycle(
        timeout: Duration,
        interrupt_grace: Duration,
        handover_grace: Duration,
        lifecycle: Arc<dyn Lifecycle>,
    ) -> Self {
        let timeout = match lifecycle.stop_budget() {
            Some(budget) => timeout.min(budget.saturating_sub(
                interrupt_grace + handover_grace + EXIT_MARGIN + STOP_BUDGET_SLACK,
            )),
            None => timeout,
        };
        Self {
            inner: Arc::new(Inner {
                timeout,
                interrupt_grace,
                handover_grace,
                draining: CancellationToken::new(),
                draining_since: OnceLock::new(),
                interrupt: CancellationToken::new(),
                abandon: CancellationToken::new(),
                drained: CancellationToken::new(),
                stopped_every_release: AtomicBool::new(false),
                tracker: TaskTracker::new(),
                stopping: AtomicBool::new(false),
                paused: AtomicBool::new(false),
                claims: watch::Sender::new(0),
                lifecycle,
                busy: tokio::sync::Mutex::new(Signalled::Idle),
            }),
        }
    }

    /// May be lower than configured, to fit the lifecycle's stop budget.
    pub fn timeout(&self) -> Duration {
        self.inner.timeout
    }

    pub fn shutdown_budget(&self) -> Duration {
        self.inner.timeout + self.inner.interrupt_grace + self.inner.handover_grace + EXIT_MARGIN
    }

    /// Within the drain window, which counts from SIGTERM, so it adds nothing
    /// to [`Self::shutdown_budget`] once the window is at least [`EXIT_MARGIN`];
    /// a shorter window can be overrun by up to the difference.
    pub fn at_sigterm_grace(&self) -> Duration {
        self.inner.timeout.clamp(EXIT_MARGIN, AT_SIGTERM_GRACE)
    }

    pub fn shutdown_deadline(&self) -> Duration {
        self.shutdown_budget() + DEADLINE_SLACK
    }

    pub fn is_draining(&self) -> bool {
        self.inner.draining.is_cancelled()
    }

    pub fn accepting_work(&self) -> Result<(), Closed> {
        if self.is_draining() {
            Err(Closed::Draining)
        } else if self.inner.stopping.load(Ordering::SeqCst) {
            Err(Closed::Stopping)
        } else if self.inner.paused.load(Ordering::SeqCst) {
            Err(Closed::Paused)
        } else {
            Ok(())
        }
    }

    pub fn mark_stopping(&self) {
        if !self.inner.stopping.swap(true, Ordering::SeqCst) {
            tracing::info!(
                held = self.held(),
                "the platform is stopping this process: no new releases are claimed, \
                 in-flight releases continue"
            );
        }
    }

    pub fn set_admission(&self, admission: &Admission) {
        let paused = matches!(admission, Admission::Paused(_));
        if self.inner.paused.swap(paused, Ordering::SeqCst) == paused {
            return;
        }
        match admission {
            Admission::Paused(reason) => tracing::info!(
                held = self.held(),
                %reason,
                "claiming paused: no new releases are claimed, in-flight releases continue"
            ),
            Admission::Accepting => tracing::info!("claiming resumed"),
        }
    }

    /// Claims in progress plus releases running in this process.
    pub fn held(&self) -> usize {
        *self.inner.claims.borrow()
    }

    pub fn watch_held(&self) -> watch::Receiver<usize> {
        self.inner.claims.subscribe()
    }

    pub fn lifecycle(&self) -> Arc<dyn Lifecycle> {
        self.inner.lifecycle.clone()
    }

    /// Every claim signals busy, so a platform deadline counts from the newest
    /// claim. Hold the guard until the release is finished or handed off.
    pub async fn begin_claim(&self) -> Result<ClaimGuard, Refusal> {
        self.accepting_work().map_err(Refusal::Closed)?;
        self.inner.claims.send_modify(|held| *held += 1);
        let guard = ClaimGuard {
            inner: self.inner.clone(),
        };
        {
            let mut busy = self.inner.busy.lock().await;
            *busy = Signalled::Unknown;
            if let Err(e) = self.inner.lifecycle.on_busy(true).await {
                *busy = Signalled::Unknown;
                return Err(Refusal::Lifecycle(e));
            }
            *busy = Signalled::Busy;
        }
        match self.inner.lifecycle.is_stopping().await {
            Ok(false) => {}
            Ok(true) => {
                self.mark_stopping();
                return Err(Refusal::Closed(Closed::Stopping));
            }
            Err(e) => return Err(Refusal::Lifecycle(e)),
        }
        self.accepting_work().map_err(Refusal::Closed)?;
        Ok(guard)
    }

    /// Admits and tracks work that runs outside the scheduler's spawn loop.
    /// The tracker token keeps graceful drain waiting until the work finishes
    /// or is cancelled; the claim keeps the worker busy for the platform.
    pub async fn begin_tracked_claim(&self) -> Result<TrackedClaim, Refusal> {
        let claim = self.begin_claim().await?;
        let token = self.inner.tracker.token();
        self.accepting_work().map_err(Refusal::Closed)?;
        Ok(TrackedClaim {
            _claim: claim,
            _token: token,
        })
    }

    /// Signals idle once nothing is held. Safe to call repeatedly: it retries
    /// a failed signal and does nothing when already idle.
    pub async fn go_idle(&self) -> anyhow::Result<()> {
        let mut busy = self.inner.busy.lock().await;
        if *busy == Signalled::Idle || self.held() > 0 {
            return Ok(());
        }
        match self.inner.lifecycle.on_busy(false).await {
            Ok(()) => {
                *busy = Signalled::Idle;
                Ok(())
            }
            Err(e) => {
                *busy = Signalled::Unknown;
                Err(e)
            }
        }
    }

    pub fn draining(&self) -> CancellationToken {
        self.inner.draining.clone()
    }

    pub fn drained(&self) -> CancellationToken {
        self.inner.drained.clone()
    }

    pub fn stopped_every_release(&self) -> bool {
        self.inner.drained.is_cancelled() && self.inner.stopped_every_release.load(Ordering::SeqCst)
    }

    pub fn in_flight(&self) -> usize {
        self.inner.tracker.len()
    }

    pub fn spawn<F>(&self, task: F)
    where
        F: Future<Output = ()> + Send + 'static,
    {
        self.inner.tracker.spawn(task);
    }

    pub async fn run_release<T>(
        &self,
        work: impl Future<Output = anyhow::Result<T>>,
    ) -> anyhow::Result<T> {
        let work = AssertUnwindSafe(INTERRUPT.scope(self.inner.interrupt.clone(), work))
            .catch_unwind()
            .map(|result| match result {
                Ok(result) => result,
                Err(panic) => {
                    let message = panic
                        .downcast_ref::<&str>()
                        .map(|s| s.to_string())
                        .or_else(|| panic.downcast_ref::<String>().cloned())
                        .unwrap_or_else(|| "unknown panic".into());
                    tracing::error!("release task panicked: {message}");
                    Err(anyhow::anyhow!("release task panicked: {message}"))
                }
            });
        tokio::select! {
            biased;
            result = work => result,
            _ = self.inner.abandon.cancelled() => Err(Interrupted::new(
                TofuExit::Killed,
                "the release did not finish within the drain window",
            )
            .into()),
        }
    }

    /// [`Self::run_release`] that can also be stopped on its own: once `stop`
    /// fires, the work is interrupted (SIGINT to terraform) and abandoned
    /// after the interrupt grace, like a shutdown does to every release.
    pub async fn run_release_stoppable<T>(
        &self,
        work: impl Future<Output = anyhow::Result<T>>,
        stop: CancellationToken,
    ) -> anyhow::Result<T> {
        let interrupt = self.inner.interrupt.child_token();
        let interrupt_grace = self.inner.interrupt_grace;
        let work = AssertUnwindSafe(INTERRUPT.scope(interrupt.clone(), work))
            .catch_unwind()
            .map(|result| match result {
                Ok(result) => result,
                Err(panic) => {
                    let message = panic
                        .downcast_ref::<&str>()
                        .map(|s| s.to_string())
                        .or_else(|| panic.downcast_ref::<String>().cloned())
                        .unwrap_or_else(|| "unknown panic".into());
                    tracing::error!("release task panicked: {message}");
                    Err(anyhow::anyhow!("release task panicked: {message}"))
                }
            });
        tokio::select! {
            biased;
            result = work => result,
            _ = self.inner.abandon.cancelled() => Err(Interrupted::new(
                TofuExit::Killed,
                "the release did not finish within the drain window",
            )
            .into()),
            _ = async {
                stop.cancelled().await;
                interrupt.cancel();
                tokio::time::sleep(interrupt_grace).await;
            } => Err(Interrupted::new(
                TofuExit::Killed,
                "the release was stopped and did not exit on interrupt",
            )
            .into()),
        }
    }

    /// Stops claiming at once; [`ReleaseDrain::drain`] counts its window from
    /// the first call.
    pub fn start_draining(&self) {
        if self.inner.draining_since.set(Instant::now()).is_err() {
            return;
        }
        self.inner.draining.cancel();
        self.inner.tracker.close();

        tracing::info!(
            in_flight = self.in_flight(),
            timeout_secs = self.inner.timeout.as_secs(),
            "draining: no new releases are claimed, waiting for in-flight releases"
        );
    }

    pub async fn drain(&self) -> DrainOutcome {
        let _drained = self.inner.drained.clone().drop_guard();
        self.start_draining();

        let since = *self
            .inner
            .draining_since
            .get()
            .expect("start_draining records when the drain began");
        let window = (since + self.inner.timeout).saturating_duration_since(Instant::now());
        if self.wait(window).await {
            tracing::info!("drained: every in-flight release finished");
            self.mark_stopped();
            return DrainOutcome::Finished;
        }

        tracing::warn!(
            in_flight = self.in_flight(),
            "drain window over, interrupting releases that are still running"
        );
        self.inner.interrupt.cancel();
        if self.wait(self.inner.interrupt_grace).await {
            self.mark_stopped();
            return DrainOutcome::Interrupted;
        }

        tracing::warn!(
            in_flight = self.in_flight(),
            "releases did not stop on interrupt, abandoning them and failing them now"
        );
        self.inner.abandon.cancel();
        if self.wait(self.inner.handover_grace).await {
            self.mark_stopped();
            return DrainOutcome::HandedOver;
        }

        tracing::error!(
            in_flight = self.in_flight(),
            "release tasks still running at shutdown; the release reaper will fail them"
        );
        DrainOutcome::Stuck
    }

    fn mark_stopped(&self) {
        self.inner
            .stopped_every_release
            .store(true, Ordering::SeqCst);
    }

    async fn wait(&self, limit: Duration) -> bool {
        tokio::time::timeout(limit, self.inner.tracker.wait())
            .await
            .is_ok()
    }
}

pub fn interrupt_signal() -> Option<CancellationToken> {
    INTERRUPT.try_with(CancellationToken::clone).ok()
}

pub fn ensure_not_interrupted() -> anyhow::Result<()> {
    match interrupt_signal() {
        Some(interrupt) if interrupt.is_cancelled() => Err(Interrupted {
            tofu_exit: TofuExit::Graceful,
            detail: None,
        }
        .into()),
        _ => Ok(()),
    }
}

pub async fn wait_interruptible(
    child: &mut tokio::process::Child,
) -> anyhow::Result<std::process::ExitStatus> {
    let Some(interrupt) = interrupt_signal() else {
        return Ok(child.wait().await?);
    };

    tokio::select! {
        biased;
        exit = child.wait() => Ok(exit?),
        _ = interrupt.cancelled() => {
            if let Some(pid) = child.id().and_then(|pid| i32::try_from(pid).ok()) {
                unsafe {
                    libc::kill(pid, libc::SIGINT);
                }
            }
            let exit = child.wait().await?;
            if exit.success() {
                Ok(exit)
            } else {
                Err(Interrupted::new(
                    TofuExit::Graceful,
                    format!("the process stopped on interrupt ({exit})"),
                )
                .into())
            }
        }
    }
}

/// Builds forest-server's shutdown order. At SIGTERM `at_sigterm` stops and
/// claiming closes; `after_drain` keeps serving until the release drain is
/// over, because in-flight releases depend on it. What has not stopped by its
/// stage's grace is aborted: [`ReleaseDrain::at_sigterm_grace`] after SIGTERM,
/// [`EXIT_MARGIN`] after the drain.
pub fn staged_shutdown(drain: &ReleaseDrain, at_sigterm: Stage, after_drain: Stage) -> Mad {
    let mut mad = Mad::builder();
    mad.add(
        at_sigterm
            .and(CloseClaims(drain.clone()))
            .cancellation(Some(drain.at_sigterm_grace())),
    )
    .add(
        after_drain
            .pre_stop(AwaitDrain(drain.clone()))
            .cancellation(Some(EXIT_MARGIN)),
    )
    .shutdown_deadline(drain.shutdown_deadline());
    mad
}

struct CloseClaims(ReleaseDrain);

impl Component for CloseClaims {
    fn info(&self) -> ComponentInfo {
        "forest-server/release-drain".into()
    }

    async fn run(&self, cancellation_token: CancellationToken) -> Result<(), MadError> {
        cancellation_token.cancelled().await;
        self.0.start_draining();
        Ok(())
    }
}

struct AwaitDrain(ReleaseDrain);

impl PreStop for AwaitDrain {
    fn wait(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(async move {
            let outcome = self.0.drain().await;
            tracing::info!(
                ?outcome,
                "release drain over, stopping what releases depended on"
            );
        })
    }

    fn label(&self) -> String {
        "after the release drain".into()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    use anyhow::Context as _;

    use super::*;

    fn short_drain() -> ReleaseDrain {
        ReleaseDrain::with_graces(
            Duration::from_millis(300),
            Duration::from_millis(300),
            Duration::from_millis(300),
        )
    }

    fn release_task(
        drain: &ReleaseDrain,
        work: impl Future<Output = anyhow::Result<()>> + Send + 'static,
    ) -> tokio::sync::oneshot::Receiver<anyhow::Result<()>> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        let runner = drain.clone();
        drain.spawn(async move {
            let result = runner.run_release(work).await;
            let _ = tx.send(result);
        });
        rx
    }

    #[tokio::test]
    async fn a_release_that_finishes_within_the_drain_window_completes() {
        let drain = short_drain();
        let outcome = release_task(&drain, async {
            tokio::time::sleep(Duration::from_millis(50)).await;
            Ok(())
        });

        assert_eq!(drain.drain().await, DrainOutcome::Finished);
        assert!(
            outcome.await.unwrap().is_ok(),
            "the release ran to completion instead of being cut off"
        );
        assert!(drain.drained().is_cancelled());
    }

    #[tokio::test]
    async fn a_release_that_stops_on_interrupt_reports_the_interruption_itself() {
        let drain = short_drain();
        let outcome = release_task(&drain, async {
            let interrupt = interrupt_signal().expect("releases run with an interrupt signal");
            interrupt.cancelled().await;
            anyhow::bail!("{INTERRUPTED}: stopped cleanly")
        });

        assert_eq!(drain.drain().await, DrainOutcome::Interrupted);
        let error = outcome.await.unwrap().unwrap_err().to_string();
        assert!(error.contains(INTERRUPTED), "got {error:?}");
    }

    #[tokio::test]
    async fn a_release_still_running_after_the_interrupt_is_failed_before_shutdown() {
        let drain = short_drain();
        let outcome = release_task(&drain, std::future::pending());

        assert_eq!(drain.drain().await, DrainOutcome::HandedOver);
        let error = outcome
            .await
            .expect("the task reported its outcome before the drain returned")
            .unwrap_err()
            .to_string();
        assert!(
            error.contains(INTERRUPTED),
            "the release fails as interrupted rather than waiting for the reaper, got {error:?}"
        );
    }

    #[tokio::test]
    async fn an_abandoned_release_is_an_interruption_whose_process_was_killed() {
        let drain = short_drain();
        let outcome = release_task(&drain, std::future::pending());

        drain.drain().await;
        let error = outcome.await.unwrap().unwrap_err();
        assert_eq!(interruption(&error), Some(TofuExit::Killed));
    }

    #[tokio::test]
    async fn a_step_refused_after_the_interrupt_is_a_graceful_interruption_through_context() {
        let drain = short_drain();
        let outcome = release_task(&drain, async {
            interrupt_signal().unwrap().cancelled().await;
            ensure_not_interrupted().context("terraform plan")?;
            Ok(())
        });

        drain.drain().await;
        let error = outcome.await.unwrap().unwrap_err();
        assert_eq!(interruption(&error), Some(TofuExit::Graceful));
    }

    #[test]
    fn a_failure_that_only_says_interrupted_is_not_an_interruption() {
        let error = anyhow::anyhow!("{INTERRUPTED}: the process stopped on interrupt (exit 1)")
            .context("terraform apply failed");
        assert_eq!(interruption(&error), None);
    }

    #[tokio::test]
    async fn a_panicking_release_fails_instead_of_unwinding_through_the_scheduler() {
        let drain = short_drain();
        let outcome = release_task(&drain, async {
            if interrupt_signal().is_some() {
                panic!("provider exploded");
            }
            Ok(())
        });

        assert_eq!(drain.drain().await, DrainOutcome::Finished);
        let error = outcome
            .await
            .expect("the task reported its outcome")
            .unwrap_err()
            .to_string();
        assert_eq!(error, "release task panicked: provider exploded");
    }

    #[tokio::test]
    async fn a_drain_that_stopped_every_release_says_so_and_a_stuck_one_does_not() {
        let clean = short_drain();
        assert!(!clean.stopped_every_release(), "not before the drain");
        assert_eq!(clean.drain().await, DrainOutcome::Finished);
        assert!(clean.stopped_every_release());

        let stuck = short_drain();
        stuck.spawn(std::future::pending());
        assert_eq!(stuck.drain().await, DrainOutcome::Stuck);
        assert!(!stuck.stopped_every_release());
    }

    #[tokio::test]
    async fn the_drain_marks_the_server_as_draining_before_waiting() {
        let drain = short_drain();
        assert!(!drain.is_draining());

        let observed = Arc::new(AtomicBool::new(false));
        let watcher = drain.clone();
        let seen = observed.clone();
        drain.spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            seen.store(watcher.is_draining(), Ordering::SeqCst);
        });

        drain.drain().await;
        assert!(
            observed.load(Ordering::SeqCst),
            "work that checks the gate during the drain sees it closed"
        );
        assert!(drain.is_draining());
    }

    #[tokio::test]
    async fn an_interrupted_child_process_gets_sigint_and_may_stop_cleanly() {
        let interrupt = CancellationToken::new();
        let mut child = tokio::process::Command::new("sh")
            .args(["-c", "trap 'exit 3' INT; while true; do sleep 0.05; done"])
            .kill_on_drop(true)
            .spawn()
            .unwrap();

        let trigger = interrupt.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(200)).await;
            trigger.cancel();
        });

        let error = INTERRUPT
            .scope(interrupt, wait_interruptible(&mut child))
            .await
            .unwrap_err()
            .to_string();
        assert!(
            error.contains(INTERRUPTED) && error.contains('3'),
            "the child ran its SIGINT handler (exit 3) instead of being killed, got {error:?}"
        );
    }

    #[tokio::test]
    async fn no_new_process_starts_once_interrupted() {
        let interrupt = CancellationToken::new();
        interrupt.cancel();
        let result = INTERRUPT
            .scope(interrupt, async { ensure_not_interrupted() })
            .await;
        assert!(result.is_err());
        assert!(
            ensure_not_interrupted().is_ok(),
            "outside a release nothing is interrupted"
        );
    }

    mod claims {
        use std::sync::Mutex;

        use forest_ecs_task::{EcsLifecycle, Timing, fake::FakeTask};

        use super::*;

        fn ecs(task: &Arc<FakeTask>) -> ReleaseDrain {
            ReleaseDrain::with_lifecycle(
                DEFAULT_DRAIN_TIMEOUT,
                INTERRUPT_GRACE,
                HANDOVER_GRACE,
                Arc::new(EcsLifecycle::new(task.clone(), Timing::default())),
            )
        }

        #[tokio::test]
        async fn stopping_closes_the_gate_for_good_and_a_pause_until_it_is_lifted() {
            let drain = ReleaseDrain::new(DEFAULT_DRAIN_TIMEOUT);
            assert_eq!(drain.accepting_work(), Ok(()));

            drain.set_admission(&Admission::Paused("newer deployment".into()));
            assert_eq!(drain.accepting_work(), Err(Closed::Paused));
            assert!(matches!(
                drain.begin_claim().await,
                Err(Refusal::Closed(Closed::Paused))
            ));
            drain.set_admission(&Admission::Accepting);
            assert_eq!(drain.accepting_work(), Ok(()));

            drain.mark_stopping();
            drain.set_admission(&Admission::Accepting);
            assert_eq!(drain.accepting_work(), Err(Closed::Stopping));
        }

        #[tokio::test]
        async fn a_claim_is_held_until_its_guard_drops() {
            let drain = ReleaseDrain::new(DEFAULT_DRAIN_TIMEOUT);
            let first = drain.begin_claim().await.unwrap();
            let second = drain.begin_claim().await.unwrap();
            assert_eq!(drain.held(), 2);
            drop(first);
            assert_eq!(drain.held(), 1);
            drop(second);
            assert_eq!(drain.held(), 0);
        }

        #[tokio::test]
        async fn a_task_ecs_stops_while_protection_lands_refuses_the_claim() {
            let task = Arc::new(FakeTask::running());
            let drain = ecs(&task);
            task.stop_on_protect();

            assert!(matches!(
                drain.begin_claim().await,
                Err(Refusal::Closed(Closed::Stopping))
            ));
            assert_eq!(drain.held(), 0, "the refused claim holds nothing");
            assert_eq!(drain.accepting_work(), Err(Closed::Stopping));

            drain.go_idle().await.unwrap();
            assert!(
                !task.protected(),
                "the refused claim's protection is dropped"
            );
        }

        #[tokio::test]
        async fn a_claim_that_cannot_be_protected_on_ecs_is_refused_and_only_that_claim() {
            let task = Arc::new(FakeTask::running());
            let drain = ecs(&task);
            task.fail_protection(true);

            assert!(matches!(
                drain.begin_claim().await,
                Err(Refusal::Lifecycle(_))
            ));
            assert_eq!(drain.held(), 0);
            assert_eq!(drain.accepting_work(), Ok(()));

            task.fail_protection(false);
            drain.go_idle().await.unwrap();
            assert_eq!(
                task.protection_calls(),
                vec![false],
                "a failed request may have landed, so idle still unprotects"
            );
            drain
                .begin_claim()
                .await
                .expect("admitted once protection works");
        }

        #[tokio::test]
        async fn a_claim_whose_stop_check_fails_on_ecs_is_refused() {
            let task = Arc::new(FakeTask::running());
            let drain = ecs(&task);
            task.fail_metadata(true);
            assert!(matches!(
                drain.begin_claim().await,
                Err(Refusal::Lifecycle(_))
            ));
        }

        #[tokio::test(start_paused = true)]
        async fn every_claim_restarts_the_protection_deadline_and_idle_ends_it() {
            let task = Arc::new(FakeTask::running());
            let drain = ecs(&task);

            let a = drain.begin_claim().await.unwrap();
            tokio::time::advance(Duration::from_secs(19 * 60)).await;
            let claimed_b = tokio::time::Instant::now();
            let b = drain.begin_claim().await.unwrap();

            let last = *task.protection_expiries().last().unwrap();
            assert!(
                last >= claimed_b + Duration::from_secs(20 * 60),
                "step B gets its own 20 minutes, not what is left of A's"
            );

            drop(a);
            drain.go_idle().await.unwrap();
            assert!(task.protected(), "B is still held");
            drop(b);
            drain.go_idle().await.unwrap();
            assert_eq!(task.protection_calls(), vec![true, true, false]);
        }

        struct SlowLifecycle {
            calls: Mutex<Vec<bool>>,
            admission: watch::Sender<Admission>,
            idle_started: tokio::sync::Notify,
        }

        #[async_trait::async_trait]
        impl Lifecycle for SlowLifecycle {
            async fn on_busy(&self, busy: bool) -> anyhow::Result<()> {
                if !busy {
                    self.idle_started.notify_one();
                }
                tokio::time::sleep(Duration::from_millis(if busy { 30 } else { 50 })).await;
                self.calls.lock().unwrap().push(busy);
                Ok(())
            }

            async fn is_stopping(&self) -> anyhow::Result<bool> {
                Ok(false)
            }

            fn admission(&self) -> watch::Receiver<Admission> {
                self.admission.subscribe()
            }
        }

        #[tokio::test]
        async fn interleaved_claims_and_idle_signals_leave_the_last_signal_matching_the_count() {
            let lifecycle = Arc::new(SlowLifecycle {
                calls: Mutex::new(Vec::new()),
                admission: watch::Sender::new(Admission::Accepting),
                idle_started: tokio::sync::Notify::new(),
            });
            let drain = ReleaseDrain::with_lifecycle(
                DEFAULT_DRAIN_TIMEOUT,
                INTERRUPT_GRACE,
                HANDOVER_GRACE,
                lifecycle.clone(),
            );

            let first = drain.begin_claim().await.unwrap();
            drop(first);
            let idle = tokio::spawn({
                let drain = drain.clone();
                async move { drain.go_idle().await }
            });
            lifecycle.idle_started.notified().await;
            let second = drain.begin_claim().await.unwrap();
            idle.await.unwrap().unwrap();
            drain.go_idle().await.unwrap();

            assert_eq!(drain.held(), 1);
            assert_eq!(
                *lifecycle.calls.lock().unwrap(),
                vec![true, false, true],
                "the claim that raced the idle signal sent its busy signal after it"
            );
            drop(second);
            drain.go_idle().await.unwrap();
            assert_eq!(lifecycle.calls.lock().unwrap().last(), Some(&false));
        }

        #[test]
        fn the_drain_after_sigterm_fits_the_lifecycles_stop_budget() {
            let task = Arc::new(FakeTask::running());
            let fargate = ecs(&task);
            assert_eq!(fargate.timeout(), Duration::from_secs(85));
            assert!(
                fargate.shutdown_budget() < Duration::from_secs(120),
                "SIGINT and the handover finish before Fargate's SIGKILL"
            );

            let anywhere = ReleaseDrain::new(DEFAULT_DRAIN_TIMEOUT);
            assert_eq!(anywhere.timeout(), Duration::from_secs(1200));
        }
    }

    mod stages {
        use std::sync::Mutex;

        use forest_ecs_task::{EcsLifecycle, Timing, fake::FakeTask};
        use notmad::stage;

        use super::*;

        #[derive(Debug, Clone, Copy)]
        struct Stopped {
            at: Duration,
            in_flight: usize,
            stopped_every_release: bool,
        }

        /// Records what it saw when asked to stop; `Hangs` never stops.
        enum Probe {
            Stops(ReleaseDrain, Instant, Arc<Mutex<Option<Stopped>>>),
            Hangs,
        }

        impl Component for Probe {
            async fn run(&self, cancellation_token: CancellationToken) -> Result<(), MadError> {
                match self {
                    Probe::Stops(drain, start, seen) => {
                        cancellation_token.cancelled().await;
                        *seen.lock().unwrap() = Some(Stopped {
                            at: start.elapsed(),
                            in_flight: drain.in_flight(),
                            stopped_every_release: drain.stopped_every_release(),
                        });
                        Ok(())
                    }
                    Probe::Hangs => std::future::pending().await,
                }
            }
        }

        fn run(
            mut mad: Mad,
            shutdown: &CancellationToken,
        ) -> tokio::task::JoinHandle<Result<(), MadError>> {
            mad.signals(false).shutdown_on(shutdown.clone());
            tokio::spawn(async move { mad.run().await })
        }

        #[tokio::test(start_paused = true)]
        async fn sigterm_stops_the_first_stage_at_once_and_the_second_only_after_the_drain() {
            let drain =
                ReleaseDrain::with_graces(Duration::from_secs(60), INTERRUPT_GRACE, HANDOVER_GRACE);
            let start = Instant::now();
            let reaper = Arc::new(Mutex::new(None));
            let state_backend = Arc::new(Mutex::new(None));
            let mad = staged_shutdown(
                &drain,
                stage(Probe::Stops(drain.clone(), start, reaper.clone())),
                stage(Probe::Stops(drain.clone(), start, state_backend.clone())),
            );
            let shutdown = CancellationToken::new();
            let running = run(mad, &shutdown);

            let release = release_task(&drain, async {
                tokio::time::sleep(Duration::from_secs(30)).await;
                Ok(())
            });
            tokio::time::sleep(Duration::from_secs(1)).await;
            shutdown.cancel();
            tokio::time::sleep(Duration::from_millis(10)).await;

            assert_eq!(drain.accepting_work(), Err(Closed::Draining));
            let reaper = reaper
                .lock()
                .unwrap()
                .expect("the first stage stopped at SIGTERM");
            assert!(
                reaper.at < Duration::from_secs(2),
                "stopped at {:?}",
                reaper.at
            );
            assert_eq!(reaper.in_flight, 1, "the release was still running");
            assert!(
                state_backend.lock().unwrap().is_none(),
                "what the release depends on keeps serving"
            );

            running.await.unwrap().unwrap();
            release.await.unwrap().unwrap();
            let state_backend = state_backend.lock().unwrap().unwrap();
            assert!(
                state_backend.at >= Duration::from_secs(30),
                "stopped at {:?}, before the release finished",
                state_backend.at
            );
            assert_eq!(state_backend.in_flight, 0);
            assert!(
                state_backend.stopped_every_release,
                "the heartbeat may deregister: the drain has stopped every release"
            );
        }

        #[tokio::test(start_paused = true)]
        async fn a_stage_that_will_not_stop_and_a_stuck_release_still_exit_within_the_budget() {
            let drain = ReleaseDrain::with_lifecycle(
                DEFAULT_DRAIN_TIMEOUT,
                INTERRUPT_GRACE,
                HANDOVER_GRACE,
                Arc::new(EcsLifecycle::new(
                    Arc::new(FakeTask::running()),
                    Timing::default(),
                )),
            );
            let mad = staged_shutdown(&drain, stage(Probe::Hangs), stage(Probe::Hangs));
            let shutdown = CancellationToken::new();
            let running = run(mad, &shutdown);
            drain.spawn(std::future::pending());

            tokio::time::sleep(Duration::from_secs(1)).await;
            let start = Instant::now();
            shutdown.cancel();
            running.await.unwrap().unwrap();

            let took = start.elapsed();
            assert!(
                took <= drain.shutdown_budget(),
                "took {took:?}, budget {:?}",
                drain.shutdown_budget()
            );
            assert!(
                took >= drain.shutdown_budget() - Duration::from_millis(100),
                "the drain used its whole window before giving up, took {took:?}"
            );
            assert!(
                took < drain.shutdown_deadline(),
                "the stage graces end it, not the deadline"
            );
            assert!(!drain.stopped_every_release());
        }

        struct MidIteration {
            iteration: Duration,
            finished: Arc<AtomicBool>,
            dropped: Arc<Mutex<Option<Duration>>>,
            start: Instant,
        }

        impl Component for MidIteration {
            async fn run(&self, cancellation_token: CancellationToken) -> Result<(), MadError> {
                let _dropped = SetOnDrop(self.dropped.clone(), self.start);
                tokio::time::sleep(Duration::from_secs(1)).await;
                tokio::time::sleep(self.iteration).await;
                self.finished.store(true, Ordering::SeqCst);
                cancellation_token.cancelled().await;
                Ok(())
            }
        }

        struct SetOnDrop(Arc<Mutex<Option<Duration>>>, Instant);

        impl Drop for SetOnDrop {
            fn drop(&mut self) {
                *self.0.lock().unwrap() = Some(self.1.elapsed());
            }
        }

        fn mid_iteration(iteration: Duration, start: Instant) -> MidIteration {
            MidIteration {
                iteration,
                finished: Arc::new(AtomicBool::new(false)),
                dropped: Arc::new(Mutex::new(None)),
                start,
            }
        }

        #[tokio::test(start_paused = true)]
        async fn an_iteration_in_progress_at_sigterm_finishes_within_the_first_stages_grace() {
            let drain =
                ReleaseDrain::with_graces(Duration::from_secs(60), INTERRUPT_GRACE, HANDOVER_GRACE);
            let start = Instant::now();
            let reaper = mid_iteration(Duration::from_secs(20), start);
            let finished = reaper.finished.clone();
            let state_backend = Arc::new(Mutex::new(None));
            let shutdown = CancellationToken::new();
            let running = run(
                staged_shutdown(
                    &drain,
                    stage(reaper),
                    stage(Probe::Stops(drain.clone(), start, state_backend.clone())),
                ),
                &shutdown,
            );

            tokio::time::sleep(Duration::from_secs(2)).await;
            assert!(!drain.is_draining(), "nothing stops before SIGTERM");
            shutdown.cancel();
            running.await.unwrap().unwrap();

            assert!(
                finished.load(Ordering::SeqCst),
                "the reaper wrote its whole iteration instead of being aborted mid-way"
            );
            let state_backend = state_backend.lock().unwrap().unwrap();
            assert!(
                state_backend.at >= Duration::from_secs(21),
                "the second stage waited for the iteration, stopped at {:?}",
                state_backend.at
            );
        }

        #[tokio::test(start_paused = true)]
        async fn a_first_stage_component_past_its_grace_is_aborted_while_the_drain_still_serves() {
            let drain =
                ReleaseDrain::with_graces(Duration::from_secs(60), INTERRUPT_GRACE, HANDOVER_GRACE);
            let start = Instant::now();
            let release = release_task(&drain, async {
                tokio::time::sleep(Duration::from_secs(50)).await;
                Ok(())
            });
            let reaper = mid_iteration(Duration::from_secs(600), start);
            let (finished, dropped) = (reaper.finished.clone(), reaper.dropped.clone());
            let state_backend = Arc::new(Mutex::new(None));
            let shutdown = CancellationToken::new();
            let running = run(
                staged_shutdown(
                    &drain,
                    stage(reaper),
                    stage(Probe::Stops(drain.clone(), start, state_backend.clone())),
                ),
                &shutdown,
            );

            tokio::time::sleep(Duration::from_secs(2)).await;
            shutdown.cancel();
            running.await.unwrap().unwrap();
            release.await.unwrap().unwrap();

            let dropped = dropped.lock().unwrap().expect("the reaper was aborted");
            let sigterm = Duration::from_secs(2);
            assert!(
                dropped >= sigterm + drain.at_sigterm_grace()
                    && dropped < sigterm + drain.at_sigterm_grace() + Duration::from_secs(1),
                "aborted at {dropped:?}, not at its grace"
            );
            assert!(!finished.load(Ordering::SeqCst));
            let state_backend = state_backend.lock().unwrap().unwrap();
            assert!(
                state_backend.at >= Duration::from_secs(50) && state_backend.stopped_every_release,
                "the second stage still waited for the release, stopped at {:?}",
                state_backend.at
            );
        }

        struct ClaimsThenHangs {
            drain: ReleaseDrain,
            renewals: Arc<Mutex<Vec<Duration>>>,
            start: Instant,
            release: Mutex<Option<tokio::sync::oneshot::Sender<anyhow::Result<()>>>>,
        }

        impl Component for ClaimsThenHangs {
            async fn run(&self, _: CancellationToken) -> Result<(), MadError> {
                let (renewals, start) = (self.renewals.clone(), self.start);
                let keeper = crate::services::release_jobs::LeaseKeeper::start_with(
                    move |_| {
                        renewals.lock().unwrap().push(start.elapsed());
                        async { Ok(true) }
                    },
                    crate::services::release_jobs::JobScope {
                        job_id: "job".into(),
                        fence: 1,
                    },
                    Instant::now(),
                );
                let tx = self.release.lock().unwrap().take().unwrap();
                let runner = self.drain.clone();
                self.drain.spawn(async move {
                    let result = runner
                        .run_release(async {
                            tokio::select! {
                                _ = keeper.lost.cancelled() => anyhow::bail!("self-fenced"),
                                _ = tokio::time::sleep(Duration::from_secs(75)) => Ok(()),
                            }
                        })
                        .await;
                    let _ = tx.send(result);
                });
                std::future::pending().await
            }
        }

        #[tokio::test(start_paused = true)]
        async fn a_release_jobs_lease_and_the_watchdog_outlive_an_aborted_first_stage_until_the_drain_ends()
         {
            let drain = ReleaseDrain::with_lifecycle(
                DEFAULT_DRAIN_TIMEOUT,
                INTERRUPT_GRACE,
                HANDOVER_GRACE,
                Arc::new(EcsLifecycle::new(
                    Arc::new(FakeTask::running()),
                    Timing::default(),
                )),
            );
            let start = Instant::now();
            let renewals = Arc::new(Mutex::new(Vec::new()));
            let (tx, release) = tokio::sync::oneshot::channel();
            let scheduler = ClaimsThenHangs {
                drain: drain.clone(),
                renewals: renewals.clone(),
                start,
                release: Mutex::new(Some(tx)),
            };
            let watchdog = Arc::new(Mutex::new(None));
            let shutdown = CancellationToken::new();
            let running = run(
                staged_shutdown(
                    &drain,
                    stage(scheduler),
                    stage(Probe::Stops(drain.clone(), start, watchdog.clone())),
                ),
                &shutdown,
            );

            tokio::time::sleep(Duration::from_secs(1)).await;
            shutdown.cancel();
            running.await.unwrap().unwrap();

            release
                .await
                .unwrap()
                .expect("the lease kept renewing, so the job never self-fenced");
            let last_renewal = *renewals.lock().unwrap().last().unwrap();
            assert!(
                last_renewal
                    > Duration::from_secs(1)
                        + drain.at_sigterm_grace()
                        + crate::services::release_jobs::SELF_FENCE_AFTER,
                "renewals went on after the first stage was aborted, last at {last_renewal:?}"
            );
            let watchdog = watchdog.lock().unwrap().unwrap();
            assert!(
                watchdog.at >= Duration::from_secs(75) && watchdog.stopped_every_release,
                "the watchdog stopped only after the drain, at {:?}",
                watchdog.at
            );
        }

        struct ClosesNever;

        impl Component for ClosesNever {
            async fn run(&self, cancellation_token: CancellationToken) -> Result<(), MadError> {
                cancellation_token.cancelled().await;
                Ok(())
            }

            async fn close(&self) -> Result<(), MadError> {
                std::future::pending().await
            }
        }

        #[tokio::test(start_paused = true)]
        async fn a_close_that_hangs_ends_at_the_deadline_below_the_stop_budget() {
            let drain = ReleaseDrain::with_lifecycle(
                DEFAULT_DRAIN_TIMEOUT,
                INTERRUPT_GRACE,
                HANDOVER_GRACE,
                Arc::new(EcsLifecycle::new(
                    Arc::new(FakeTask::running()),
                    Timing::default(),
                )),
            );
            let mad = staged_shutdown(&drain, stage(ClosesNever), stage(ClosesNever));
            let shutdown = CancellationToken::new();
            let running = run(mad, &shutdown);
            drain.spawn(std::future::pending());

            tokio::time::sleep(Duration::from_secs(1)).await;
            let start = Instant::now();
            shutdown.cancel();
            running.await.unwrap().unwrap();

            let took = start.elapsed();
            assert!(
                took >= drain.shutdown_deadline() - Duration::from_millis(100)
                    && took <= drain.shutdown_deadline(),
                "took {took:?}, deadline {:?}",
                drain.shutdown_deadline()
            );
            assert!(took < Duration::from_secs(120));
        }

        struct Returns;

        impl Component for Returns {
            async fn run(&self, _: CancellationToken) -> Result<(), MadError> {
                Ok(())
            }
        }

        #[tokio::test(start_paused = true)]
        async fn the_drain_runs_even_when_everything_after_it_has_already_returned() {
            let drain =
                ReleaseDrain::with_graces(Duration::from_secs(60), INTERRUPT_GRACE, HANDOVER_GRACE);
            let release = release_task(&drain, async {
                tokio::time::sleep(Duration::from_secs(30)).await;
                Ok(())
            });
            let mad = staged_shutdown(&drain, stage(Returns), stage(Returns).and(Returns));

            run(mad, &CancellationToken::new()).await.unwrap().unwrap();
            assert!(drain.stopped_every_release());
            release.await.unwrap().unwrap();
        }

        #[test]
        fn the_stage_timeouts_fit_the_shutdown_budget_and_the_stop_budget() {
            let drain = ReleaseDrain::with_lifecycle(
                DEFAULT_DRAIN_TIMEOUT,
                INTERRUPT_GRACE,
                HANDOVER_GRACE,
                Arc::new(EcsLifecycle::new(
                    Arc::new(FakeTask::running()),
                    Timing::default(),
                )),
            );
            let topology = staged_shutdown(&drain, stage(Returns), stage(Returns)).topology();
            let grace = |index: usize| {
                topology.stages[index]
                    .grace
                    .expect("every stage is bounded")
            };

            assert!(
                grace(0) <= drain.timeout(),
                "the drain window counts from SIGTERM, so the first stage's grace runs inside it"
            );
            assert_eq!(
                topology.stages[1].pre_stop_timeout, None,
                "the drain gate bounds itself, so notmad never cuts it short"
            );
            assert_eq!(
                drain.timeout() + INTERRUPT_GRACE + HANDOVER_GRACE + grace(1),
                drain.shutdown_budget()
            );
            assert!(drain.shutdown_budget() < drain.shutdown_deadline());
            assert!(drain.shutdown_deadline() < Duration::from_secs(120));
        }

        #[test]
        fn the_first_stages_grace_stays_inside_a_short_drain_window_and_never_below_the_exit_margin()
         {
            let grace = |secs| ReleaseDrain::new(Duration::from_secs(secs)).at_sigterm_grace();
            assert_eq!(grace(1200), AT_SIGTERM_GRACE);
            assert_eq!(grace(12), Duration::from_secs(12));
            assert_eq!(grace(1), EXIT_MARGIN);
        }
    }
}
