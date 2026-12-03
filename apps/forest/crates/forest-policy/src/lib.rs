//! Policy decisions for releases. The plan-approval gate and a pipeline
//! `policy` stage both [`evaluate`] compiled policies against a
//! [`ReleaseContext`] and [`combine`] the results.

mod context;
mod decision;
mod engine;
mod fixtures;
mod plan;

pub use context::{ImageMove, ReleaseContext, StageInfo, StageKind};
pub use decision::{Decision, Outcome, combine};
pub use engine::{CompiledPolicy, Evaluation, Limits, PolicyError, compile, evaluate};
pub use fixtures::{Fixture, FixtureResult, run_fixtures};
pub use plan::{
    ContainerChange, HIDDEN, KNOWN_AFTER_APPLY, Plan, PlanChange, PlanError, SENSITIVE, Summary,
    reduce,
};
