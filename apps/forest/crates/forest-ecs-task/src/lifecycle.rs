use std::{sync::Arc, time::Duration};

use async_trait::async_trait;
use forest_lifecycle::{Admission, Lifecycle};
use notmad::{Component, ComponentInfo, MadError};
use tokio::sync::{Mutex, watch};
use tokio_util::sync::CancellationToken;

use crate::{Deployment, EcsTask, FARGATE_STOP_BUDGET, PROTECTION};

const STOPPING: &str = "ECS is stopping this task";

#[derive(Debug, Clone, Copy)]
pub struct Timing {
    pub stopping_poll: Duration,
    pub deployment_poll: Duration,
    pub protection_renewal: Duration,
    pub stop_budget: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            stopping_poll: Duration::from_secs(5),
            deployment_poll: Duration::from_secs(15),
            protection_renewal: Duration::from_secs(5 * 60),
            stop_budget: FARGATE_STOP_BUDGET,
        }
    }
}

/// Clones share state: hand one to the release drain and add another to the
/// notmad runtime, which runs the polls; without that the admission never
/// changes.
#[derive(Clone)]
pub struct EcsLifecycle {
    task: Arc<dyn EcsTask>,
    timing: Timing,
    admission: Arc<watch::Sender<Admission>>,
    /// Held across each protection request, so a renewal never lands after an idle signal.
    busy: Arc<Mutex<bool>>,
}

impl EcsLifecycle {
    pub fn new(task: Arc<dyn EcsTask>, timing: Timing) -> Self {
        Self {
            task,
            timing,
            admission: Arc::new(watch::Sender::new(Admission::Accepting)),
            busy: Arc::new(Mutex::new(false)),
        }
    }

    async fn renew_protection(&self) {
        let busy = self.busy.lock().await;
        if !*busy {
            return;
        }
        if let Err(e) = self.task.set_protection(true, PROTECTION).await {
            tracing::warn!("renewing ECS task protection failed: {e:#}");
        }
    }

    async fn check_stopping(&self) {
        match self.task.metadata().await {
            Ok(meta) if meta.is_stopping() => {
                self.admission.send_if_modified(|admission| {
                    let stopping = Admission::Paused(STOPPING.to_string());
                    let changed = *admission != stopping;
                    *admission = stopping;
                    changed
                });
            }
            Ok(_) => {}
            Err(e) => tracing::warn!("reading the ECS task metadata failed: {e:#}"),
        }
    }

    async fn check_deployment(&self) {
        let deployment = match self.task.metadata().await {
            Ok(meta) => self.task.deployment(&meta).await,
            Err(e) => Err(e),
        };
        let wanted = match deployment {
            Ok(Deployment::Current) => Admission::Accepting,
            Ok(Deployment::Superseded { mine, primary }) => Admission::Paused(format!(
                "this task's deployment {mine} is no longer PRIMARY ({primary} is)"
            )),
            Err(e) => {
                tracing::warn!(
                    "checking this task's ECS deployment failed, keeping the last answer: {e:#}"
                );
                return;
            }
        };
        self.admission.send_if_modified(|admission| {
            if *admission == Admission::Paused(STOPPING.to_string()) || *admission == wanted {
                return false;
            }
            *admission = wanted;
            true
        });
    }
}

#[async_trait]
impl Lifecycle for EcsLifecycle {
    async fn on_busy(&self, busy: bool) -> anyhow::Result<()> {
        let mut signalled = self.busy.lock().await;
        *signalled = busy;
        self.task.set_protection(busy, PROTECTION).await
    }

    async fn is_stopping(&self) -> anyhow::Result<bool> {
        Ok(self.task.metadata().await?.is_stopping())
    }

    fn admission(&self) -> watch::Receiver<Admission> {
        self.admission.subscribe()
    }

    fn stop_budget(&self) -> Option<Duration> {
        Some(self.timing.stop_budget)
    }
}

impl Component for EcsLifecycle {
    fn info(&self) -> ComponentInfo {
        "forest/ecs-lifecycle".into()
    }

    async fn run(&self, cancellation_token: CancellationToken) -> Result<(), MadError> {
        let mut stopping = tokio::time::interval(self.timing.stopping_poll);
        let mut deployment = tokio::time::interval(self.timing.deployment_poll);
        let mut renewal = tokio::time::interval_at(
            tokio::time::Instant::now() + self.timing.protection_renewal,
            self.timing.protection_renewal,
        );
        stopping.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        deployment.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        renewal.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                _ = cancellation_token.cancelled() => return Ok(()),
                _ = stopping.tick() => self.check_stopping().await,
                _ = deployment.tick() => self.check_deployment().await,
                _ = renewal.tick() => self.renew_protection().await,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::FakeTask;

    fn started(task: &Arc<FakeTask>) -> (EcsLifecycle, CancellationToken) {
        let lifecycle = EcsLifecycle::new(
            task.clone(),
            Timing {
                stopping_poll: Duration::from_millis(20),
                deployment_poll: Duration::from_millis(20),
                ..Timing::default()
            },
        );
        let stop = CancellationToken::new();
        tokio::spawn({
            let lifecycle = lifecycle.clone();
            let stop = stop.clone();
            async move { lifecycle.run(stop).await }
        });
        (lifecycle, stop)
    }

    async fn eventually(
        drain: &mut watch::Receiver<Admission>,
        what: &str,
        check: impl Fn(&Admission) -> bool,
    ) {
        let waited = tokio::time::timeout(Duration::from_secs(2), async {
            while !check(&drain.borrow_and_update()) {
                drain.changed().await.unwrap();
            }
        })
        .await;
        assert!(waited.is_ok(), "{what}, got {:?}", drain.borrow());
    }

    #[tokio::test]
    async fn busy_is_twenty_minutes_of_task_protection_and_the_stop_budget_is_fargates() {
        let task = Arc::new(FakeTask::running());
        let lifecycle = EcsLifecycle::new(task.clone(), Timing::default());
        let before = tokio::time::Instant::now();
        lifecycle.on_busy(true).await.unwrap();
        assert!(task.protected());
        assert!(task.protection_expiries()[0] >= before + Duration::from_secs(20 * 60));
        lifecycle.on_busy(false).await.unwrap();
        assert!(!task.protected());
        assert_eq!(lifecycle.stop_budget(), Some(Duration::from_secs(120)));
    }

    #[tokio::test(start_paused = true)]
    async fn protection_is_renewed_while_busy_and_never_after_idle() {
        let task = Arc::new(FakeTask::running());
        let (lifecycle, stop) = started(&task);
        lifecycle.on_busy(true).await.unwrap();
        tokio::time::sleep(Duration::from_secs(16 * 60)).await;
        assert_eq!(task.protection_calls(), vec![true, true, true, true]);
        assert!(
            task.protection_expiries().last().unwrap()
                > &(tokio::time::Instant::now() + Duration::from_secs(10 * 60)),
            "a step longer than one protection window stays protected"
        );

        lifecycle.on_busy(false).await.unwrap();
        tokio::time::sleep(Duration::from_secs(16 * 60)).await;
        assert!(!task.protected(), "idle is not renewed");
        stop.cancel();
    }

    #[tokio::test]
    async fn a_task_ecs_stops_pauses_claiming_for_good() {
        let task = Arc::new(FakeTask::running());
        let (lifecycle, stop) = started(&task);
        let mut drain = lifecycle.admission();

        task.stop();
        eventually(&mut drain, "the stopping poll pauses claiming", |a| {
            *a == Admission::Paused(STOPPING.into())
        })
        .await;
        assert!(lifecycle.is_stopping().await.unwrap());

        task.set_deployment(Ok(Deployment::Current));
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert_eq!(
            *drain.borrow(),
            Admission::Paused(STOPPING.into()),
            "a current deployment does not undo a stop"
        );
        stop.cancel();
    }

    #[tokio::test]
    async fn a_superseded_deployment_pauses_claiming_until_it_is_current_again() {
        let task = Arc::new(FakeTask::running());
        let (lifecycle, stop) = started(&task);
        let mut drain = lifecycle.admission();

        task.set_deployment(Ok(Deployment::Superseded {
            mine: "ecs-svc/1".into(),
            primary: "ecs-svc/2".into(),
        }));
        eventually(
            &mut drain,
            "a newer running PRIMARY pauses claiming",
            |a| matches!(a, Admission::Paused(reason) if reason.contains("ecs-svc/2")),
        )
        .await;

        task.set_deployment(Err("throttled".into()));
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert!(
            matches!(*drain.borrow(), Admission::Paused(_)),
            "a failed check keeps the last answer"
        );

        task.set_deployment(Ok(Deployment::Current));
        eventually(&mut drain, "a rollback resumes claiming", |a| {
            *a == Admission::Accepting
        })
        .await;
        stop.cancel();
    }
}
