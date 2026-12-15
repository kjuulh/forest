use std::time::Duration;

use forest_infrastructure::ports::state_blobs::StateBlobs;
use forest_persistence::terraform_state::StateGate;
use notmad::{Component, ComponentInfo, MadError};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::Error;

#[derive(Clone)]
pub struct StateGc {
    gate: StateGate,
    collector: StateBlobs,
    scopes: Vec<String>,
}

impl StateGc {
    pub(super) fn new(gate: StateGate, collector: StateBlobs, scopes: Vec<String>) -> Self {
        Self {
            gate,
            collector,
            scopes,
        }
    }

    pub async fn pass(&self, scope_id: &str) -> Result<(), Error> {
        if !self.scopes.iter().any(|scope| scope == scope_id) {
            return Ok(());
        }
        let mut first_error = None;
        for (id, version) in self.gate.claim_abandoned(scope_id).await? {
            if let Err(error) = self.collect(scope_id, id, version).await {
                first_error.get_or_insert(error);
            }
        }
        first_error.map_or(Ok(()), Err)
    }

    async fn collect(&self, scope_id: &str, id: Uuid, pinned: Option<String>) -> Result<(), Error> {
        let version = match pinned {
            Some(version) => version,
            None => {
                let Some(version) = self.collector.abandon_version(scope_id, id).await? else {
                    return Ok(());
                };
                version
            }
        };
        // Recheck the gate even for a resumed deletion, and never rediscover a pinned version.
        let Some(version) = self.gate.select_gc_version(scope_id, id, &version).await? else {
            return Ok(());
        };
        self.collector
            .delete_abandoned_version(scope_id, id, &version)
            .await?;
        Ok(self.gate.finish_gc(scope_id, id, &version).await?)
    }
}

impl Component for StateGc {
    fn info(&self) -> ComponentInfo {
        "forest-server/protected-state-gc".into()
    }

    async fn run(&self, cancel: CancellationToken) -> Result<(), MadError> {
        let mut tick = tokio::time::interval(Duration::from_secs(60));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut scopes = self.scopes.iter().cycle();
        loop {
            tokio::select! {
                () = cancel.cancelled() => return Ok(()),
                _ = tick.tick() => {}
            }
            if let Some(scope_id) = scopes.next() {
                tokio::select! {
                    () = cancel.cancelled() => return Ok(()),
                    result = self.pass(scope_id) => {
                        if let Err(error) = result {
                            tracing::warn!(%error, "protected state garbage collection failed");
                        }
                    }
                }
            }
        }
    }
}
