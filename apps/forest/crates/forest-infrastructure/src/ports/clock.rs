use std::sync::Arc;

use chrono::{DateTime, Utc};

/// Now, as a value a feature holds. The domain takes time as a value on the command, so a feature
/// reads the clock once, at its edge, and a test injects a clock that stands still.
pub trait ClockPort: Send + Sync {
    fn now(&self) -> DateTime<Utc>;
}

#[derive(Clone)]
pub struct Clock(Arc<dyn ClockPort>);

impl Clock {
    pub fn new(port: impl ClockPort + 'static) -> Self {
        Self(Arc::new(port))
    }

    /// The process clock, which is what production holds.
    pub fn system() -> Self {
        Self::new(SystemClock)
    }

    pub fn now(&self) -> DateTime<Utc> {
        self.0.now()
    }
}

pub struct SystemClock;

impl ClockPort for SystemClock {
    fn now(&self) -> DateTime<Utc> {
        Utc::now()
    }
}
