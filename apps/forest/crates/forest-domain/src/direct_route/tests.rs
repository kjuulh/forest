use super::*;

fn deployment(env: &str, selector: &str, kind: &str) -> DeploymentItem {
    DeploymentItem {
        env: env.into(),
        destination: selector.into(),
        destination_type: kind.into(),
        config: None,
    }
}

fn candidate(environment: &'static str, name: &'static str, kind: &'static str) -> Target<'static> {
    Target {
        environment,
        name,
        kind,
    }
}

#[test]
fn implicit_routes_use_the_candidate_manifest_and_do_not_mix_environments() {
    let candidates = [
        candidate("prod", "a-app", "app"),
        candidate("dev", "dev-b", "app"),
        candidate("dev", "dev-a", "app"),
        candidate("dev", "dev-db", "database"),
    ];
    let base = [
        deployment("prod", "^a-app$", "app"),
        deployment("dev", "^dev-a$", "app"),
    ];
    let merge = [
        deployment("prod", "^a-app$", "app"),
        deployment("dev", "^dev-(a|b)$", "app"),
    ];
    let names = |manifest: &[DeploymentItem]| {
        select_direct(candidates.to_vec(), &[], manifest, |target| *target, |_| {})
            .unwrap()
            .iter()
            .map(|target| target.name)
            .collect::<Vec<_>>()
    };
    assert_eq!(names(&base), ["dev-a", "a-app"]);
    assert_eq!(names(&merge), ["dev-b", "dev-a", "a-app"]);
}

#[test]
fn named_targets_override_declarations_but_fail_atomically_if_one_is_missing() {
    let candidates = vec![candidate("dev", "requested", "database")];
    let declarations = [deployment("dev", "^app$", "app")];
    let mut warned = Vec::new();
    let selected = select_direct(
        candidates.clone(),
        &["requested".into()],
        &declarations,
        |target| *target,
        |notice| match notice {
            SelectionNotice::ExplicitOverride(target) => warned.push(target.name.to_string()),
            _ => panic!("expected explicit override"),
        },
    )
    .unwrap();
    assert_eq!(warned, ["requested"]);
    assert_eq!(selected[0].name, "requested");
    assert!(
        matches!(select_direct(candidates, &["requested".into(), "missing".into()], &declarations, |target| *target, |_| panic!("missing explicit destination selected")), Err(DirectRouteError::MissingNamed(missing)) if missing == ["missing"])
    );
}

#[test]
fn absent_and_incompatible_targets_are_distinct_decisions() {
    let declared = [deployment("prod", "^api$", "app")];
    assert!(matches!(
        select_direct::<Target>(vec![], &[], &declared, |target| *target, |_| {}),
        Err(DirectRouteError::NoCandidates)
    ));
    let result = select_direct(
        vec![candidate("dev", "db", "database")],
        &[],
        &declared,
        |target| *target,
        |_| {},
    );
    assert!(
        matches!(result, Err(DirectRouteError::NoDeclaredMatch(message)) if message == "this project declares no destinations for environment 'dev', and none of what it holds (db (database)) is of a type the artifact renders (app)")
    );
}
