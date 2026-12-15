//! Dependency ordering shared by live pipeline validation and route preview.
//! This is display order, never an execution schedule: a ready set can run
//! concurrently and runtime gates still depend on stage state.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum DependencyError<'a> {
    #[error("pipeline must have at least one stage")]
    Empty,
    #[error("stage '{stage}' depends on '{dependency}' which does not exist")]
    Missing { stage: &'a str, dependency: &'a str },
    #[error("stage '{0}' depends on itself")]
    SelfDependency(&'a str),
    #[error("pipeline contains a cycle")]
    Cycle,
}

/// Returns the lexically first available stage at each step. An invalid
/// graph never yields a partial order, even when it has runnable roots.
pub fn dependency_order<'a, Stage>(
    stages: &'a HashMap<String, Stage>,
    dependencies: impl Fn(&'a Stage) -> &'a [String],
) -> Result<Vec<&'a str>, DependencyError<'a>> {
    if stages.is_empty() {
        return Err(DependencyError::Empty);
    }

    let mut remaining = HashMap::with_capacity(stages.len());
    let mut dependents: HashMap<&str, Vec<&str>> = HashMap::new();
    let mut ready = BinaryHeap::new();
    for (stage, definition) in stages {
        let stage = stage.as_str();
        let deps = dependencies(definition);
        remaining.insert(stage, deps.len());
        if deps.is_empty() {
            ready.push(Reverse(stage));
        }
        for dependency in deps {
            if dependency == stage {
                return Err(DependencyError::SelfDependency(stage));
            }
            if !stages.contains_key(dependency) {
                return Err(DependencyError::Missing { stage, dependency });
            }
            dependents.entry(dependency).or_default().push(stage);
        }
    }

    let mut order = Vec::with_capacity(stages.len());
    while let Some(Reverse(stage)) = ready.pop() {
        order.push(stage);
        if let Some(children) = dependents.get(stage) {
            for child in children {
                let left = remaining.get_mut(child).expect("each child is a stage");
                *left -= 1;
                if *left == 0 {
                    ready.push(Reverse(child));
                }
            }
        }
    }
    if order.len() != stages.len() {
        return Err(DependencyError::Cycle);
    }
    Ok(order)
}

#[cfg(test)]
mod tests;
