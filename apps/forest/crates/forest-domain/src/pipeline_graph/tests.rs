use super::*;

fn graph<const N: usize>(rows: [(&str, &[&str]); N]) -> HashMap<String, Vec<String>> {
    rows.into_iter()
        .map(|(stage, deps)| {
            (
                stage.to_owned(),
                deps.iter().map(|d| (*d).to_owned()).collect(),
            )
        })
        .collect()
}

#[test]
fn display_order_keeps_gate_and_plan_dependencies_and_orders_parallel_stages() {
    let rows: [(&str, &[&str]); 5] = [
        ("deploy-prod", &["wait-for-health", "plan-prod"]),
        ("wait-for-health", &["deploy-dev"]),
        ("verify-docs", &[]),
        ("plan-prod", &["deploy-dev", "deploy-dev"]),
        ("deploy-dev", &[]),
    ];
    let expected = [
        "deploy-dev",
        "plan-prod",
        "verify-docs",
        "wait-for-health",
        "deploy-prod",
    ];
    assert_eq!(
        dependency_order(&graph(rows), Vec::as_slice).unwrap(),
        expected
    );
    let mut reversed = rows;
    reversed.reverse();
    assert_eq!(
        dependency_order(&graph(reversed), Vec::as_slice).unwrap(),
        expected
    );
}

#[test]
fn invalid_dependency_paths_do_not_produce_display_order() {
    assert_eq!(
        dependency_order(&graph([]), Vec::as_slice),
        Err(DependencyError::Empty)
    );
    assert_eq!(
        dependency_order(&graph([("apply", &["plan"])]), Vec::as_slice),
        Err(DependencyError::Missing {
            stage: "apply",
            dependency: "plan"
        }),
    );
    assert_eq!(
        dependency_order(&graph([("apply", &["apply"])]), Vec::as_slice),
        Err(DependencyError::SelfDependency("apply")),
    );
    let with_detached_cycle = graph([("docs", &[]), ("plan", &["apply"]), ("apply", &["plan"])]);
    assert_eq!(
        dependency_order(&with_detached_cycle, Vec::as_slice),
        Err(DependencyError::Cycle)
    );
}
