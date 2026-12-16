use forest_domain::native_route::{Catalog, TERRAFORM};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

fn catalog(rows: &Value) -> Result<Catalog, forest_domain::native_route::Refused> {
    Catalog::parse(&serde_json::to_vec(rows).unwrap())
}

fn bindings() -> Value {
    let rows = [
        (
            "data",
            "data-dev",
            "data-dev",
            "f398de0a-ccab-4089-82b4-2d5914b3d18c",
        ),
        (
            "data",
            "data",
            "data-prod",
            "80e7ef8c-25c6-48ff-9f29-38aaa6b5e5b9",
        ),
        (
            "platform",
            "dev",
            "platform-dev",
            "4b2f8ef0-a9ae-4d71-9b72-10ac2befe857",
        ),
        (
            "platform",
            "prod",
            "platform-prod",
            "95ad1687-0a7b-47e0-9301-d78df5d637f2",
        ),
    ];
    Value::Array(rows.into_iter().enumerate().map(|(i,(project,env,dest,env_id))| {
        let n = i as u128;
        json!({
            "organisation":"understory", "project":format!("infrastructure-{project}"), "project_id":Uuid::from_u128(1+n/2),
            "repository":format!("https://github.com/understory-io/infrastructure-{project}"), "git_ref":format!("refs/heads/{env}"),
            "environment":env,"environment_id":env_id,"destination":dest,"destination_id":Uuid::from_u128(10+n),
            "pipeline_id":Uuid::from_u128(20+n), "approved":{"artifact_id":Uuid::from_u128(30+n), "commit":"a".repeat(40),
                "files":{".terraform.lock.hcl":format!("{:x}",Sha256::digest("lock")),"forest/config.json":format!("{:x}",Sha256::digest("config"))}}
        })
    }).collect())
}

#[test]
fn core_prod_plaintext_intake_requires_the_exact_prod_binding() {
    let mut row = bindings()[3].clone();
    row["project"] = json!("infrastructure-core");
    row["repository"] = json!("https://github.com/understory-io/infrastructure-core");
    row["destination"] = json!("core-prod");
    row["approved"]["intake_sha256"] = json!("d".repeat(64));
    assert!(catalog(&json!([row.clone()])).is_ok());

    for (field, input) in [
        ("git_ref", "refs/heads/dev"),
        ("environment", "dev"),
        (
            "repository",
            "https://github.com/understory-io/infrastructure-platform",
        ),
        ("organisation", "another-org"),
    ] {
        let mut wrong = row.clone();
        wrong[field] = json!(input);
        assert!(catalog(&json!([wrong])).is_err());
    }
}

#[test]
fn stripe_intake_keeps_the_branch_and_forest_environment_distinct() {
    for (branch, environment, wrong) in [
        ("dev", "stripe-dev", "refs/heads/prod"),
        ("prod", "stripe-prod", "refs/heads/dev"),
    ] {
        let mut row = bindings()[3].clone();
        row["project"] = json!("infrastructure-stripe");
        row["repository"] = json!("https://github.com/understory-io/infrastructure-stripe");
        row["destination"] = json!(environment);
        row["environment"] = json!(environment);
        row["git_ref"] = json!(format!("refs/heads/{branch}"));
        row["approved"]["intake_sha256"] = json!("d".repeat(64));
        assert!(catalog(&json!([row.clone()])).is_ok());

        let mut ordinary = row.clone();
        ordinary["approved"]
            .as_object_mut()
            .unwrap()
            .remove("intake_sha256");
        assert!(catalog(&json!([ordinary])).is_err());

        let mut wrong_environment = row.clone();
        wrong_environment["environment"] = json!(branch);
        assert!(catalog(&json!([wrong_environment])).is_err());
        row["git_ref"] = json!(wrong);
        assert!(catalog(&json!([row])).is_err());
    }
}

#[test]
fn intake_pins_the_approval_and_never_admits_a_writer_or_an_approval() {
    let mut rows = bindings();
    rows[0]["approved"]["intake_sha256"] = json!("d".repeat(64));
    let routes = catalog(&rows).unwrap();
    let route = routes
        .select(Uuid::from_u128(1), &["data-dev".into()], &[], true)
        .unwrap();
    let now = chrono::DateTime::from_timestamp(1_800_000_000, 0).unwrap();
    assert!(route.intake_clearance(now).is_err());
    let verified = Catalog::load::<forest_domain::native_route::Refused>(
        &serde_json::to_vec(&rows).unwrap(),
        |_| Ok(now),
    )
    .unwrap();
    let cleared = verified
        .select(Uuid::from_u128(1), &["data-dev".into()], &[], true)
        .unwrap();
    assert!(
        cleared
            .intake_clearance(now - chrono::Duration::seconds(1))
            .is_ok()
    );
    assert!(cleared.intake_clearance(now).is_err());
    let plan = "plan-data-dev";
    let deploy = "deploy-data-dev";
    let mut stages = json!({(plan): {"type":"plan","environment":"data-dev","auto_approve":false,"destroy":false,"depends_on":[]}});
    let snapshot = route.snapshot(&stages).unwrap();
    assert_eq!(
        forest_domain::native_route::intake_stage(&snapshot),
        Some(plan)
    );
    assert_eq!(snapshot[plan]["native_intake"], "d".repeat(64));
    stages[deploy] = json!({"type":"deploy","environment":"data-dev","depends_on":[plan]});
    assert!(route.snapshot(&stages).is_err());
    let release = Uuid::now_v7();
    let mut states = json!({(plan):{"status":"ACTIVE","release_ids":[release]}});
    route
        .check_dispatch("plan", Some(plan), &states, release)
        .unwrap();
    states[plan]["approval_status"] = json!("APPROVED");
    assert!(
        route
            .check_dispatch("plan", Some(plan), &states, release)
            .is_err()
    );
    states[plan]["status"] = json!("SUCCEEDED");
    states[deploy] = json!({"status":"ACTIVE","release_ids":[release]});
    assert!(
        route
            .check_dispatch("deploy", Some(deploy), &states, release)
            .is_err()
    );
    rows[0]["approved"]["intake_sha256"] = json!("short");
    assert!(catalog(&rows).is_err());
}

#[test]
fn approval_cannot_extend_the_plaintext_exception_to_another_route_or_a_fork() {
    let mut rows = bindings();
    for row in rows.as_array_mut().unwrap() {
        row["approved"]["intake_sha256"] = json!("d".repeat(64));
    }
    catalog(&rows).unwrap();
    let mut row = rows[0].clone();
    row["project"] = json!("infrastructure-finance");
    row["environment"] = json!("finance");
    row["destination"] = json!("finance");
    row["repository"] = json!("https://github.com/understory-io/infrastructure-finance");
    row["git_ref"] = json!("refs/heads/main");
    catalog(&json!([row])).unwrap();
    for (field, value) in [
        ("organisation", "another"),
        ("destination", "finance-archive"),
        ("environment", "prod"),
        ("project", "infrastructure-core"),
        (
            "repository",
            "https://github.com/fork/infrastructure-finance",
        ),
        ("git_ref", "refs/heads/unreviewed"),
    ] {
        let mut other = row.clone();
        other[field] = json!(value);
        assert!(catalog(&json!([other])).is_err(), "{field}");
        other["approved"]
            .as_object_mut()
            .unwrap()
            .remove("intake_sha256");
        catalog(&json!([other])).unwrap();
    }
}

#[test]
fn bootstrap_intake_is_bound_to_its_own_main_and_environment() {
    for (root, other) in [("aws", "iam-core"), ("iam-core", "aws")] {
        let mut row = bindings()[0].clone();
        row["approved"]["intake_sha256"] = json!("d".repeat(64));
        row["project"] = json!(format!("infrastructure-{root}"));
        row["repository"] = json!(format!(
            "https://github.com/understory-io/infrastructure-{root}"
        ));
        row["environment"] = json!(root);
        row["destination"] = json!(root);
        row["git_ref"] = json!("refs/heads/main");
        catalog(&json!([row])).unwrap();
        let mut promotion = row.clone();
        promotion["approved"]
            .as_object_mut()
            .unwrap()
            .remove("intake_sha256");
        assert!(catalog(&json!([promotion])).is_err());
        promotion["destination"] = json!("other");
        assert!(catalog(&json!([promotion])).is_err());
        promotion["project"] = json!("another-project");
        promotion["project_id"] = json!(
            forest_domain::native_route::bootstrap::Root::named(root)
                .unwrap()
                .project()
        );
        assert!(catalog(&json!([promotion])).is_err());
        promotion.as_object_mut().unwrap().remove("approved");
        catalog(&json!([promotion])).unwrap();
        for (field, value) in [
            ("environment", other),
            ("destination", other),
            ("git_ref", "refs/heads/restore/main"),
        ] {
            let mut wrong = row.clone();
            wrong[field] = json!(value);
            assert!(catalog(&json!([wrong])).is_err());
        }
    }
}

#[test]
fn core_dev_intake_never_selects_the_production_or_restore_branch() {
    let mut row = bindings()[2].clone();
    row["approved"]["intake_sha256"] = json!("d".repeat(64));
    row["project"] = json!("infrastructure-core");
    row["repository"] = json!("https://github.com/understory-io/infrastructure-core");
    row["destination"] = json!("core-dev");
    catalog(&json!([row])).unwrap();
    for branch in ["prod", "restore/dev"] {
        row["git_ref"] = json!(format!("refs/heads/{branch}"));
        assert!(catalog(&json!([row])).is_err());
    }
}

#[test]
fn a_shared_project_accepts_only_the_selected_protected_build() {
    let rows = bindings();
    let routes = catalog(&rows).unwrap();
    for (i, row) in rows.as_array().unwrap().iter().enumerate() {
        let env = row["environment"].as_str().unwrap();
        let dest = row["destination"].as_str().unwrap();
        let project = Uuid::from_u128(1 + i as u128 / 2);
        let artifact = Uuid::from_u128(30 + i as u128);
        let route = routes.select(project, &[env.into()], &[], true).unwrap();
        let reference =
            json!({"repo_url":row["repository"],"commit_sha":"a".repeat(40),"commit_branch":env});
        let mut items =
            json!([{"env":env,"destination":format!("^{dest}$"),"destination_type":TERRAFORM}]);
        route.verify_source(artifact, &reference, &items).unwrap();
        for (field, wrong) in [
            (
                "repo_url",
                json!("https://github.com/fork/infrastructure-data"),
            ),
            ("commit_branch", rows[i ^ 1]["environment"].clone()),
            ("commit_sha", json!("b".repeat(40))),
            ("commit_sha", json!("aaaaaaa")),
        ] {
            let mut forged = reference.clone();
            forged[field] = wrong;
            assert!(route.verify_source(artifact, &forged, &items).is_err());
        }
        assert!(
            route
                .verify_source(Uuid::nil(), &reference, &items)
                .is_err()
        );
        assert!(
            route
                .verify_source(artifact, &reference, &json!([items[0], items[0]]))
                .is_err()
        );
        items[0]["destination"] = json!("^.*$");
        assert!(route.verify_source(artifact, &reference, &items).is_err());
        assert!(
            routes
                .select(project, &[env.into()], &[dest.into()], true)
                .is_err()
        );
        assert!(routes.select(project, &[env.into()], &[], false).is_err());
        assert!(
            routes
                .select(project, &[env.into(), env.into()], &[], true)
                .is_err()
        );
        assert!(routes.select(project, &[], &[], true).is_err());
        assert!(
            routes
                .select(Uuid::nil(), &[env.into()], &[], true)
                .is_err()
        );
    }
}

#[test]
fn collisions_and_missing_attestations_cannot_select_another_branch() {
    for field in [
        "destination",
        "destination_id",
        "environment",
        "environment_id",
        "pipeline_id",
        "git_ref",
    ] {
        let mut rows = bindings();
        rows[1][field] = rows[0][field].clone();
        assert!(catalog(&rows).is_err(), "{field}");
    }
    let mut rows = bindings();
    rows[0]["approved"] = Value::Null;
    let routes = catalog(&rows).unwrap();
    let route = routes
        .select(Uuid::from_u128(1), &["data-dev".into()], &[], true)
        .unwrap();
    assert!(
        route
            .verify_source(Uuid::from_u128(30), &json!({}), &json!([]))
            .is_err()
    );
    assert!(routes.reserved("understory", Uuid::nil(), "data-dev"));
    assert!(!routes.reserved("elsewhere", Uuid::nil(), "data-dev"));
}

#[test]
fn altered_incomplete_duplicate_and_foreign_deployments_are_refused() {
    let routes = catalog(&bindings()).unwrap();
    let route = routes
        .select(Uuid::from_u128(2), &["prod".into()], &[], true)
        .unwrap();
    let lock = (
        "prod/^platform-prod$/forest/terraform@1/.terraform.lock.hcl",
        "prod",
        "^platform-prod$",
        "lock",
    );
    let config = (
        "prod/^platform-prod$/forest/terraform@1/forest/config.json",
        "prod",
        "^platform-prod$",
        "config",
    );
    route.verify_files([lock, config].into_iter()).unwrap();
    assert!(route.verify_files([lock].into_iter()).is_err());
    assert!(
        route
            .verify_files([lock, lock, config].into_iter())
            .is_err()
    );
    for bad in [
        (lock.0, lock.1, lock.2, "changed"),
        (lock.0, "dev", lock.2, "lock"),
        ("other", lock.1, lock.2, "lock"),
    ] {
        assert!(route.verify_files([bad, config].into_iter()).is_err());
    }
}

#[test]
fn native_admission_checks_exact_zip_bytes_not_the_encoded_transport() {
    let mut rows = bindings();
    let name = "layers/collector.zip";
    let raw = b"\xff\0PK\x03\x04";
    let wire = forest_manifest::native_asset::encode_zip(name, raw).unwrap();
    let files = &mut rows[0]["approved"]["files"];
    files[name] = json!(format!("{:x}", Sha256::digest(raw)));
    let routes = catalog(&rows).unwrap();
    let route = routes
        .select(Uuid::from_u128(1), &["data-dev".into()], &[], true)
        .unwrap();
    let root = "data-dev/^data-dev$/forest/terraform@1/";
    let lock = format!("{root}.terraform.lock.hcl");
    let config = format!("{root}forest/config.json");
    let zip = format!("{root}{name}");
    let check = |path: &str, content: &str| {
        route.verify_files(
            [
                (lock.as_str(), "data-dev", "^data-dev$", "lock"),
                (config.as_str(), "data-dev", "^data-dev$", "config"),
                (path, "data-dev", "^data-dev$", content),
            ]
            .into_iter(),
        )
    };
    check(&zip, &wire).unwrap();
    assert!(check(&zip, &wire.replace("ff00", "ff01")).is_err());
    assert!(check(&zip, "ff00504b0304").is_err());
    assert!(check(&format!("{root}another.zip"), &wire).is_err());
    let mut other = rows.clone();
    other[0]["approved"]["files"]["secure/collector.zip"] = json!("c".repeat(64));
    assert!(catalog(&other).is_err());
}

#[test]
fn pipelines_cannot_skip_approval_or_widen_to_another_environment() {
    let routes = catalog(&bindings()).unwrap();
    let route = routes
        .select(Uuid::from_u128(1), &["data".into()], &[], true)
        .unwrap();
    let stages = json!({
        "plan-data-prod":{"type":"plan","environment":"data","destroy":false,"auto_approve":false,"depends_on":[]},
        "deploy-data-prod":{"type":"deploy","environment":"data","depends_on":["plan-data-prod"]}
    });
    let receipt = route.snapshot(&stages).unwrap();
    let mut changed = bindings();
    changed[1]["pipeline_id"] = json!(Uuid::from_u128(88));
    let replacement = catalog(&changed).unwrap();
    let new_route = replacement
        .select(Uuid::from_u128(1), &["data".into()], &[], true)
        .unwrap();
    assert_ne!(receipt, new_route.snapshot(&stages).unwrap());
    for (stage, key, value) in [
        ("plan-data-prod", "auto_approve", json!(true)),
        ("plan-data-prod", "destroy", json!(true)),
        ("deploy-data-prod", "environment", json!("data-dev")),
        ("deploy-data-prod", "depends_on", json!([])),
        ("extra", "type", json!("deploy")),
    ] {
        let mut bad = stages.clone();
        bad[stage][key] = value;
        assert!(route.snapshot(&bad).is_err());
    }
}

#[test]
fn deploy_needs_the_active_step_and_approved_predecessor() {
    let routes = catalog(&bindings()).unwrap();
    let route = routes
        .select(Uuid::from_u128(1), &["data".into()], &[], true)
        .unwrap();
    let release = Uuid::from_u128(44);
    let mut states = json!({"plan-data-prod":{"status":"SUCCEEDED","approval_status":"APPROVED"},"deploy-data-prod":{"status":"ACTIVE","release_ids":[release]}});
    let stage = Some("deploy-data-prod");
    route
        .check_dispatch("deploy", stage, &states, release)
        .unwrap();
    assert!(
        route
            .check_dispatch("deploy", None, &states, release)
            .is_err()
    );
    assert!(
        route
            .check_dispatch("plan", stage, &states, release)
            .is_err()
    );
    assert!(
        route
            .check_dispatch("deploy", stage, &states, Uuid::nil())
            .is_err()
    );
    states["plan-data-prod"]["approval_status"] = json!("AWAITING_APPROVAL");
    assert!(
        route
            .check_dispatch("deploy", stage, &states, release)
            .is_err()
    );
}
