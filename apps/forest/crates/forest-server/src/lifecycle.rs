use std::time::Duration;

use notmad::{Component, ComponentInfo, MadError};
use tokio_util::sync::CancellationToken;

use crate::release_drain::ReleaseDrain;

pub const IDLE_RETRY: Duration = Duration::from_secs(30);

pub struct LifecycleDriver {
    drain: ReleaseDrain,
    idle_retry: Duration,
}

impl LifecycleDriver {
    pub fn new(drain: ReleaseDrain) -> Self {
        Self::with_idle_retry(drain, IDLE_RETRY)
    }

    pub fn with_idle_retry(drain: ReleaseDrain, idle_retry: Duration) -> Self {
        Self { drain, idle_retry }
    }

    async fn go_idle(&self) {
        if let Err(e) = self.drain.go_idle().await {
            tracing::warn!("telling the lifecycle this replica is idle failed, retrying: {e:#}");
        }
    }
}

impl Component for LifecycleDriver {
    fn info(&self) -> ComponentInfo {
        "forest-server/lifecycle".into()
    }

    async fn run(&self, cancellation_token: CancellationToken) -> Result<(), MadError> {
        let mut admission = self.drain.lifecycle().admission();
        self.drain
            .set_admission(&admission.borrow_and_update().clone());
        let mut admission_open = true;
        let mut held = self.drain.watch_held();
        let mut retry = tokio::time::interval(self.idle_retry);
        retry.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        loop {
            tokio::select! {
                _ = cancellation_token.cancelled() => break,
                changed = admission.changed(), if admission_open => match changed {
                    Ok(()) => self.drain.set_admission(&admission.borrow_and_update().clone()),
                    Err(_) => admission_open = false,
                },
                _ = held.changed() => self.go_idle().await,
                _ = retry.tick() => self.go_idle().await,
            }
        }
        self.go_idle().await;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use forest_ecs_task::{Deployment, EcsLifecycle, Timing, fake::FakeTask};

    use super::*;
    use crate::release_drain::{Closed, HANDOVER_GRACE, INTERRUPT_GRACE};

    async fn eventually(what: &str, check: impl Fn() -> bool) {
        for _ in 0..200 {
            if check() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("{what}");
    }

    #[tokio::test]
    async fn the_driver_pauses_and_resumes_claiming_and_unprotects_when_idle() {
        let task = Arc::new(FakeTask::running());
        let ecs = EcsLifecycle::new(
            task.clone(),
            Timing {
                stopping_poll: Duration::from_millis(20),
                deployment_poll: Duration::from_millis(20),
                ..Timing::default()
            },
        );
        let drain = ReleaseDrain::with_lifecycle(
            Duration::from_secs(60),
            INTERRUPT_GRACE,
            HANDOVER_GRACE,
            Arc::new(ecs.clone()),
        );
        let stop = CancellationToken::new();
        let polls = tokio::spawn({
            let stop = stop.clone();
            async move { ecs.run(stop).await }
        });
        let driver = tokio::spawn({
            let driver = LifecycleDriver::with_idle_retry(drain.clone(), Duration::from_millis(20));
            let stop = stop.clone();
            async move { driver.run(stop).await }
        });

        let claim = drain.begin_claim().await.unwrap();
        assert!(task.protected());

        task.set_deployment(Ok(Deployment::Superseded {
            mine: "ecs-svc/1".into(),
            primary: "ecs-svc/2".into(),
        }));
        eventually("superseded pauses claiming", || {
            drain.accepting_work() == Err(Closed::Paused)
        })
        .await;
        assert!(task.protected(), "the held release keeps its protection");

        drop(claim);
        eventually("idle unprotects", || !task.protected()).await;

        task.set_deployment(Ok(Deployment::Current));
        eventually("a rollback resumes claiming", || {
            drain.accepting_work().is_ok()
        })
        .await;

        stop.cancel();
        polls.await.unwrap().unwrap();
        driver.await.unwrap().unwrap();
    }
}
