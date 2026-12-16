use super::*;
use crate::release_pipelines::StageDefinition;
use serde_json::json;

const CONFIGURATION: &str = r#"{"project":"frost","repository":"tools/ice","repository_id":792,"installation_id":35,"branch":"stable"}"#;

fn deployment(proposed: bool) -> Deployment {
    Deployment {
        destination: "ice".into(),
        environment: "production".into(),
        branch: "stable".into(),
        proposed,
        files: BTreeMap::new(),
        source_codec: false,
    }
}

#[test]
fn a_source_inventory_keeps_legacy_literals_and_checks_decoded_source_bytes() {
    use forest_manifest::native_asset::encode_source;

    let name = "image.png";
    let uri = "production/^ice$/forest/terraform@1/image.png";
    let literal = "forest-source-binary-v1:4142";
    let file = |wire| (uri, "production", "^ice$", wire);
    let mut target = deployment(false);
    target
        .files
        .insert(name.into(), format!("{:x}", Sha256::digest(literal)));
    target.verify_files([file(literal)].into_iter()).unwrap();

    target.source_codec = true;
    let encoded = encode_source(name, literal.as_bytes().into()).unwrap();
    target.verify_files([file(&encoded)].into_iter()).unwrap();
    assert!(target.verify_files([file(literal)].into_iter()).is_err());
}

#[test]
fn a_push_needs_an_exact_live_branch_policy_and_an_explicit_approval() {
    let target = deployment(false);
    let policy = json!({"target_environment":"production","branch_pattern":"^stable$"});
    let deny = json!({"target_environment":"production","branch_pattern":"^canary$"});
    assert!(target.permits([&policy]));
    assert!(!target.permits([]));
    assert!(!target.permits([&policy, &deny]));
    let mut stages = PipelineStages::from([
        (
            "plan-ice".into(),
            StageDefinition::plan("production", false, vec![]),
        ),
        (
            "deploy-ice".into(),
            StageDefinition::deploy("production", vec!["plan-ice".into()]),
        ),
    ]);
    target.validate_pipeline(&stages).unwrap();
    stages.insert(
        "plan-ice".into(),
        StageDefinition::plan("production", true, vec![]),
    );
    assert!(target.validate_pipeline(&stages).is_err());
    assert!(deployment(true).validate_pipeline(&stages).is_err());
    stages.remove("deploy-ice");
    deployment(true).validate_pipeline(&stages).unwrap();
    stages.insert(
        "plan-ice".into(),
        StageDefinition::destroy_plan("production", vec![]),
    );
    assert!(deployment(true).validate_pipeline(&stages).is_err());
}

#[test]
fn repository_installation_branch_candidate_and_actual_bytes_must_all_match() {
    let sha = "a".repeat(40);
    let reference = json!({"repo_url":"https://github.com/tools/ice","commit_branch":"stable","commit_sha":sha});
    let items =
        json!([{"env":"production","destination":"^ice$","destination_type":"forest/terraform@1"}]);
    let digest = |body: &str| format!("{:x}", Sha256::digest(body));
    let mut labels: HashMap<String, String> = [
        (TARGET, "ice".into()),
        ("forest_native_repository_id", "792".into()),
        ("forest_native_installation_id", "35".into()),
        ("forest_github_source_sha256", digest(CONFIGURATION)),
        (
            "forest_native_files",
            json!({".terraform.lock.hcl":digest("lock"),"forest/config.json":digest("config")})
                .to_string(),
        ),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_owned(), v))
    .collect();
    let bind = |metadata: &HashMap<String, String>, source: &str| {
        Revision {
            project: "frost",
            environment: "production",
            destination: "ice",
            destination_id: uuid::Uuid::from_u128(42),
            source,
            metadata,
            reference: &reference,
            items: &items,
        }
        .bind(CONFIGURATION)
    };
    assert!(bind(&labels, PUSH).is_err());
    labels.insert(DESTINATION_ID.into(), uuid::Uuid::from_u128(42).to_string());
    bind(&labels, PUSH).unwrap();
    assert!(bind(&labels, PREVIEW).is_err());
    for (name, value) in [
        ("preview", "native".to_owned()),
        ("head", "b".repeat(40)),
        ("base", "c".repeat(40)),
        ("candidate", sha),
        ("target_branch", "stable".into()),
        ("number", "51".into()),
        ("repository_id", "792".into()),
        ("installation_id", "35".into()),
    ] {
        labels.insert(format!("forest_pr_{name}"), value);
    }
    let target = bind(&labels, PREVIEW).unwrap();
    assert!(bind(&labels, PUSH).is_err());
    for (key, value) in [
        ("forest_pr_target_branch", "main"),
        (DESTINATION_ID, "00000000-0000-0000-0000-00000000002b"),
        ("forest_native_repository_id", "12"),
        ("forest_pr_installation_id", "42"),
        ("forest_pr_candidate", &"e".repeat(40)),
        ("forest_github_source_sha256", "other"),
    ] {
        let mut wrong = labels.clone();
        wrong.insert(key.into(), value.into());
        assert!(bind(&wrong, PREVIEW).is_err(), "{key}");
    }
    let lock = (
        "production/^ice$/forest/terraform@1/.terraform.lock.hcl",
        "production",
        "^ice$",
        "lock",
    );
    let config = (
        "production/^ice$/forest/terraform@1/forest/config.json",
        "production",
        "^ice$",
        "config",
    );
    target.verify_files([lock, config].into_iter()).unwrap();
    assert!(target.verify_files([lock].into_iter()).is_err());
    assert!(
        target
            .verify_files([lock, lock, config].into_iter())
            .is_err()
    );
    assert!(
        target
            .verify_files([lock, (config.0, config.1, config.2, "changed")].into_iter())
            .is_err()
    );
}

#[test]
fn a_repeated_delivery_is_the_same_revision_whatever_it_says_about_the_commit() {
    use serde_json::json;
    let stored = (
        json!({"forest_native_destination": "aws", "forest_native_files": "{}",
            "forest_pr_plan_state": "ready", "forest.author.user_id": "u-1"}),
        json!({"commit_sha": "a", "commit_branch": "main", "repo_url": "r", "commit_message": "one"}),
    );
    let again = (
        json!({"forest_native_destination": "aws", "forest_native_files": "{}",
            "forest.pr.title": "Renamed"}),
        json!({"commit_sha": "a", "commit_branch": "main", "repo_url": "r", "version": "main-a"}),
    );
    assert!(same_revision((&stored.0, &stored.1), (&again.0, &again.1)));
    for (pointer, value) in [
        ("/0/forest_native_files", json!("{\"main.tf\":\"x\"}")),
        ("/0/forest_pr_number", json!("7")),
        ("/1/commit_branch", json!("other")),
        ("/1/repo_url", json!("elsewhere")),
    ] {
        let mut other = json!([again.0, again.1]);
        match other.pointer_mut(pointer) {
            Some(slot) => *slot = value,
            None => other[0]["forest_pr_number"] = value,
        }
        assert!(
            !same_revision((&stored.0, &stored.1), (&other[0], &other[1])),
            "{pointer}"
        );
    }
}
