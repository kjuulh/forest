use std::{
    collections::BTreeMap,
    sync::{
        Arc, OnceLock, RwLock,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use mire::ProjectionHandle;
use opentelemetry::{
    KeyValue, global,
    metrics::{Counter, Meter},
};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use forest_domain::releases::projection_settings::Overrides;

const MAX_SAMPLE_AGE: Duration = Duration::from_secs(6);

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mode {
    Building,
    Shadow,
    Active,
}

#[derive(Clone)]
pub(crate) struct Registration {
    pub(crate) name: &'static str,
    pub(crate) generation: i64,
    pub(crate) subscription: String,
}

#[derive(Clone)]
pub(crate) struct ProjectionRegistry(Arc<Registry>);

struct Registry {
    entries: RwLock<BTreeMap<(&'static str, i64), Entry>>,
    shadow_counter: AtomicUsize,
    shadow_slots: Arc<Semaphore>,
    receipt_stalls: Counter<u64>,
    parity_samples: Counter<u64>,
    wait_slots: Arc<Semaphore>,
    overrides: OnceLock<Overrides>,
    strong: AtomicBool,
}

impl Default for ProjectionRegistry {
    fn default() -> Self {
        Self::with_meter(global::meter("forest-server.projections"))
    }
}

impl ProjectionRegistry {
    pub(crate) fn with_meter(meter: Meter) -> Self {
        Self(Arc::new(Registry {
            entries: RwLock::default(),
            shadow_counter: AtomicUsize::new(0),
            shadow_slots: Arc::new(Semaphore::new(1)),
            receipt_stalls: meter
                .u64_counter("forest.projection.receipt_stalls")
                .with_description(
                    "Receipt waits that timed out with an unchanged durable checkpoint",
                )
                .build(),
            parity_samples: meter
                .u64_counter("forest.projection.parity_samples")
                .with_description("Shadow comparisons at equal source versions")
                .build(),
            wait_slots: Arc::new(Semaphore::new(32)),
            strong: AtomicBool::new(false),
            overrides: OnceLock::new(),
        }))
    }
}

struct Entry {
    handle: ProjectionHandle,
    observed: Option<Instant>,
    mode: Mode,
    parity_match: bool,
    parity_mismatch: bool,
}

impl ProjectionRegistry {
    pub(crate) fn register(&self, reg: &Registration, handle: ProjectionHandle) {
        self.record_receipt_stalls(reg.name, reg.generation, 0);
        for matches in [true, false] {
            self.record_parity(reg.name, reg.generation, matches, 0);
        }
        self.0
            .entries
            .write()
            .expect("projection registry poisoned")
            .insert(
                (reg.name, reg.generation),
                Entry {
                    handle,
                    observed: None,
                    mode: Mode::Building,
                    parity_match: false,
                    parity_mismatch: false,
                },
            );
    }

    pub(crate) fn record_receipt_stalls(
        &self,
        projection: &'static str,
        generation: i64,
        count: u64,
    ) {
        self.0.receipt_stalls.add(
            count,
            &[
                KeyValue::new("projection", projection),
                KeyValue::new("generation", generation),
            ],
        );
    }

    pub(crate) fn unregister(&self, reg: &Registration) {
        self.0
            .entries
            .write()
            .expect("projection registry poisoned")
            .remove(&(reg.name, reg.generation));
    }

    pub(crate) fn shadow(&self, name: &'static str) -> Option<(i64, OwnedSemaphorePermit)> {
        let entries = self.0.entries.read().expect("projection registry poisoned");
        let generation = entries
            .iter()
            .rev()
            .find_map(|((key, generation), entry)| {
                (*key == name && entry.mode != Mode::Building && entry.usable())
                    .then_some(*generation)
            })?;
        if !self
            .0
            .shadow_counter
            .fetch_add(1, Ordering::Relaxed)
            .is_multiple_of(16)
        {
            return None;
        }
        Some((
            generation,
            self.0.shadow_slots.clone().try_acquire_owned().ok()?,
        ))
    }

    pub(crate) fn set_overrides(&self, overrides: Overrides) {
        self.0.overrides.set(overrides).ok();
    }

    pub(crate) fn overrides(&self) -> Overrides {
        self.0.overrides.get().copied().unwrap_or_default()
    }

    pub(crate) fn force_strong(&self, force: bool) {
        self.0.strong.store(force, Ordering::Relaxed);
    }

    #[cfg(test)]
    pub(crate) fn strong(&self) -> bool {
        self.0.strong.load(Ordering::Relaxed)
    }

    pub(crate) fn active(&self, name: &'static str) -> Option<(i64, ProjectionHandle)> {
        if self.0.strong.load(Ordering::Relaxed) {
            return None;
        }
        self.0
            .entries
            .read()
            .expect("projection registry poisoned")
            .iter()
            .rev()
            .find_map(|((key, generation), entry)| {
                (*key == name && entry.mode == Mode::Active && entry.usable())
                    .then(|| (*generation, entry.handle.clone()))
            })
    }

    pub(crate) fn is_active_generation(&self, name: &'static str, generation: i64) -> bool {
        !self.0.strong.load(Ordering::Relaxed)
            && self
                .0
                .entries
                .read()
                .expect("projection registry poisoned")
                .get(&(name, generation))
                .is_some_and(|entry| entry.mode == Mode::Active && entry.usable())
    }

    pub(crate) fn wait_slot(&self) -> Option<OwnedSemaphorePermit> {
        self.0.wait_slots.clone().try_acquire_owned().ok()
    }

    pub(crate) fn parity(&self, name: &'static str, generation: i64, matches: bool) {
        let first_match = {
            let mut entries = self
                .0
                .entries
                .write()
                .expect("projection registry poisoned");
            let Some(entry) = entries.get_mut(&(name, generation)) else {
                return;
            };
            let first_match = matches && !entry.parity_match;
            entry.parity_match |= matches;
            entry.parity_mismatch |= !matches;
            first_match
        };
        self.record_parity(name, generation, matches, 1);
        if first_match {
            tracing::info!(
                projection = name,
                generation,
                "release projection shadow sample matched"
            );
        }
    }

    fn record_parity(&self, name: &'static str, generation: i64, matches: bool, count: u64) {
        self.0.parity_samples.add(
            count,
            &[
                KeyValue::new("projection", name),
                KeyValue::new("generation", generation),
                KeyValue::new("outcome", if matches { "match" } else { "mismatch" }),
            ],
        );
    }

    pub(crate) fn has_parity(&self, reg: &Registration) -> bool {
        self.0
            .entries
            .read()
            .expect("projection registry poisoned")
            .get(&(reg.name, reg.generation))
            .is_some_and(|entry| entry.parity_match && !entry.parity_mismatch)
    }

    pub(crate) fn observe(&self, reg: &Registration, mode: Mode, available: bool) {
        if let Some(entry) = self
            .0
            .entries
            .write()
            .expect("projection registry poisoned")
            .get_mut(&(reg.name, reg.generation))
        {
            entry.observed = available.then(Instant::now);
            entry.mode = mode;
        }
    }
}

impl Entry {
    fn usable(&self) -> bool {
        self.observed
            .is_some_and(|at| at.elapsed() <= MAX_SAMPLE_AGE)
            && !self.parity_mismatch
    }
}
