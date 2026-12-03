use std::{sync::Mutex, time::Duration};

use async_trait::async_trait;

use crate::{Deployment, EcsTask, TaskMetadata};

pub struct FakeTask {
    state: Mutex<State>,
}

struct State {
    desired_status: String,
    stop_on_protect: bool,
    fail_protection: bool,
    fail_metadata: bool,
    deployment: Result<Deployment, String>,
    protection_attempts: usize,
    protection_calls: Vec<bool>,
    protection_expiries: Vec<tokio::time::Instant>,
}

impl FakeTask {
    pub fn running() -> Self {
        Self {
            state: Mutex::new(State {
                desired_status: "RUNNING".into(),
                stop_on_protect: false,
                fail_protection: false,
                fail_metadata: false,
                deployment: Ok(Deployment::Current),
                protection_attempts: 0,
                protection_calls: Vec::new(),
                protection_expiries: Vec::new(),
            }),
        }
    }

    pub fn stop(&self) {
        self.state.lock().unwrap().desired_status = "STOPPED".into();
    }

    /// ECS marks the task STOPPED while the protection request is in flight.
    pub fn stop_on_protect(&self) {
        self.state.lock().unwrap().stop_on_protect = true;
    }

    pub fn fail_protection(&self, fail: bool) {
        self.state.lock().unwrap().fail_protection = fail;
    }

    pub fn fail_metadata(&self, fail: bool) {
        self.state.lock().unwrap().fail_metadata = fail;
    }

    pub fn set_deployment(&self, deployment: Result<Deployment, String>) {
        self.state.lock().unwrap().deployment = deployment;
    }

    /// Protection requests made, including failed ones.
    pub fn protection_attempts(&self) -> usize {
        self.state.lock().unwrap().protection_attempts
    }

    pub fn protection_calls(&self) -> Vec<bool> {
        self.state.lock().unwrap().protection_calls.clone()
    }

    /// When each enabling request said protection ends, by the tokio clock.
    pub fn protection_expiries(&self) -> Vec<tokio::time::Instant> {
        self.state.lock().unwrap().protection_expiries.clone()
    }

    pub fn protected(&self) -> bool {
        self.protection_calls().last().copied().unwrap_or(false)
    }
}

#[async_trait]
impl EcsTask for FakeTask {
    async fn metadata(&self) -> anyhow::Result<TaskMetadata> {
        let state = self.state.lock().unwrap();
        anyhow::ensure!(!state.fail_metadata, "metadata endpoint unavailable");
        Ok(TaskMetadata {
            cluster: "arn:aws:ecs:eu-west-1:000000000000:cluster/test".into(),
            task_arn: "arn:aws:ecs:eu-west-1:000000000000:task/test/fake".into(),
            family: "forest".into(),
            revision: "1".into(),
            desired_status: state.desired_status.clone(),
        })
    }

    async fn set_protection(&self, enabled: bool, expires_in: Duration) -> anyhow::Result<()> {
        let mut state = self.state.lock().unwrap();
        state.protection_attempts += 1;
        anyhow::ensure!(!state.fail_protection, "task protection request failed");
        state.protection_calls.push(enabled);
        if enabled {
            state
                .protection_expiries
                .push(tokio::time::Instant::now() + expires_in);
        }
        if enabled && state.stop_on_protect {
            state.desired_status = "STOPPED".into();
        }
        Ok(())
    }

    async fn deployment(&self, _task: &TaskMetadata) -> anyhow::Result<Deployment> {
        self.state
            .lock()
            .unwrap()
            .deployment
            .clone()
            .map_err(anyhow::Error::msg)
    }
}
