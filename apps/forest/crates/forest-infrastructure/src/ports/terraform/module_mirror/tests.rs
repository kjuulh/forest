use std::{fs, path::Path, process::Command};

use hcl::edit::structure::Body;
use serde_json::json;
use uuid::Uuid;

use super::{fixture::*, stage_local_modules, stage_normal_modules};

fn installed(file: &Path) -> std::path::PathBuf {
    let body: Body = fs::read_to_string(file).unwrap().parse().unwrap();
    let call = body.get_blocks("module").next().unwrap();
    assert!(call.body.get_attribute("version").is_none());
    let source = call
        .body
        .get_attribute("source")
        .unwrap()
        .value
        .as_str()
        .unwrap();
    file.parent().unwrap().join(source).canonicalize().unwrap()
}

#[test]
fn stages_only_the_pinned_subtree_and_resolves_nested_registry_calls_locally() {
    let (root, mut bindings) = fixture(REGISTRY);
    registry(&root, &mut bindings);
    let job = job(V1);
    stage(&root, &bindings, &job).unwrap();
    drop(root);
    let module = installed(&job.path().join("main.tf"));
    assert!(module.starts_with(job.path().canonicalize().unwrap()));
    assert_eq!(
        fs::read_to_string(module.join("main.tf")).unwrap(),
        "output \"version\" { value = 1 }\n"
    );
    assert_eq!(fs::read(module.join("asset.txt")).unwrap(), b"\x00\xff");
    assert!(!module.join("../unapproved").exists());
    assert!(!module.join("../../.git").exists());
    let nested = installed(&module.join("nested.tf"));
    assert_eq!(
        fs::read_to_string(nested.join("main.tf")).unwrap(),
        "output \"network\" { value = 42 }\n"
    );
}

#[test]
fn nested_calls_need_the_exact_source_ref_subdirectory_and_version() {
    let (root, mut bindings) = fixture(REGISTRY);
    assert!(stage(&root, &bindings, &job(V1)).is_err());
    registry(&root, &mut bindings);
    bindings[1]["pins"][0]["version"] = json!("2.0.1");
    assert!(stage(&root, &bindings, &job(V1)).is_err());
    bindings[1]["pins"][0]["version"] = json!("2.0.0");
    for source in [
        V1.replace("/v1", "/v3"),
        V1.replace("modules/widget", "other"),
        V1.replace(".git//", ".git.extra//"),
        format!("{V1}&depth=1"),
        "git::file:///tmp/widgets".into(),
        "https://example.invalid/module.zip".into(),
        "s3::https://example.invalid/module".into(),
        "${var.source}".into(),
    ] {
        let local = job("./child");
        fs::create_dir(local.path().join("child")).unwrap();
        fs::write(
            local.path().join("child/module.tofu"),
            format!("module \"nested\" {{ source = \"{source}\" }}\n"),
        )
        .unwrap();
        assert!(stage(&root, &bindings, &local).is_err(), "{source}");
    }
}

#[test]
fn neither_artifact_nor_mirrored_modules_can_escape_their_package() {
    let (root, bindings) = fixture("module \"escape\" { source = \"../../../../sibling\" }\n");
    let escape = job(V1);
    fs::create_dir(escape.path().join("sibling")).unwrap();
    assert!(stage(&root, &bindings, &escape).is_err());
    for source in [
        "../outside",
        "./missing/../../outside",
        "/tmp/module",
        "./.forest-modules/0",
        V1,
    ] {
        assert!(stage_local_modules(job(source).path()).is_err());
    }
    let local = job("./child");
    let child = local.path().join("child");
    fs::create_dir(&child).unwrap();
    fs::create_dir(local.path().join("sibling")).unwrap();
    fs::write(
        child.join("main.tf"),
        "module \"ok\" { source = \"../sibling\" }\n",
    )
    .unwrap();
    stage_local_modules(local.path()).unwrap();
    fs::write(child.join("override.tf.json"), "{}").unwrap();
    assert!(stage_local_modules(local.path()).is_err());
}

#[cfg(unix)]
#[test]
fn symlinks_are_not_materialized_or_followed() {
    let (root, mut bindings) = fixture("");
    bindings[0]["pins"][0]["commit"] = json!(symlink_commit(&root));
    assert!(stage(&root, &bindings, &job(V1)).is_err());
    let local = job("./link");
    std::os::unix::fs::symlink(root.path(), local.path().join("link")).unwrap();
    assert!(stage_local_modules(local.path()).is_err());
}

#[test]
fn normal_mirrors_are_granted_by_destination_project_and_environment() {
    let (catalog, mut bindings) = fixture("");
    write_bindings(&catalog, &bindings);
    let load = |dest, project, env, root: &Path| {
        stage_normal_modules(catalog.path(), root, dest, project, env)
    };
    for (dest, project, env) in [
        (Uuid::now_v7(), Uuid::nil(), "test"),
        (DESTINATION, Uuid::now_v7(), "test"),
        (DESTINATION, Uuid::nil(), "other"),
    ] {
        let staged = job(V1);
        assert!(load(dest, project, env, staged.path()).is_err());
        assert!(!staged.path().join(".forest-modules").exists());
    }
    let stage = |staged: &tempfile::TempDir| load(DESTINATION, Uuid::nil(), "test", staged.path());
    let original = job(V1);
    let identity = stage(&original).unwrap();
    let contents = |root: &tempfile::TempDir| {
        fs::read_to_string(installed(&root.path().join("main.tf")).join("main.tf")).unwrap()
    };
    assert!(contents(&original).contains("value = 1"));

    let commit = bindings[0]["pins"][1]["commit"].clone();
    bindings[0]["pins"][0]["commit"] = commit;
    write_bindings(&catalog, &bindings);
    let changed = job(V1);
    assert_ne!(stage(&changed).unwrap(), identity);
    assert!(contents(&changed).contains("value = 2"));

    fs::remove_file(
        catalog
            .path()
            .join(DESTINATION.to_string())
            .join("bindings.json"),
    )
    .unwrap();
    assert!(stage(&job(V1)).is_err());
}

#[test]
fn refuses_missing_or_ambiguous_pins_and_non_commits() {
    let (root, bindings) = fixture("");
    let pin = &bindings[0]["pins"][0];
    let mut invalid = bindings.clone();
    for bad in [json!([]), json!([pin, pin])] {
        invalid[0]["pins"] = bad;
        assert!(stage(&root, &invalid, &job(V1)).is_err());
    }
    for (field, value) in [
        ("tag", "../main".into()),
        ("subdirectory", "../widget".into()),
        ("commit", "HEAD".into()),
        ("commit", "a".repeat(40)),
        ("commit", tree_oid(&root)),
    ] {
        let mut invalid = bindings.clone();
        invalid[0]["pins"][0][field] = json!(value);
        assert!(stage(&root, &invalid, &job(V1)).is_err());
    }
}

#[tokio::test]
#[ignore = "requires OpenTofu on PATH"]
async fn tofu_plans_and_applies_pinned_module_versions_offline() {
    let (root, mut bindings) = fixture(REGISTRY);
    registry(&root, &mut bindings);
    let prepare = || {
        let staged = job(V1);
        fs::write(staged.path().join("second.tf"), format!("module \"two\" {{ source = \"{V2}\" }}\noutput \"versions\" {{ value = module.one.version * 10 + module.two.version }}\n")).unwrap();
        let identity = stage(&root, &bindings, &staged).unwrap();
        (staged, identity)
    };
    let ((plan, plan_identity), (deploy, deploy_identity)) = (prepare(), prepare());
    drop(root);
    let tofu = |dir: &Path, args: &[&str]| {
        let output = Command::new("tofu")
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("HOME", dir)
            .env("CHECKPOINT_DISABLE", "1")
            .env("GIT_ALLOW_PROTOCOL", "")
            .current_dir(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    };
    let init = &["init", "-backend=false", "-input=false", "-no-color"];
    tofu(plan.path(), init);
    let output = tofu(
        plan.path(),
        &[
            "plan",
            "-refresh=false",
            "-input=false",
            "-no-color",
            "-out=plan",
        ],
    );
    assert!(output.contains("versions = 12"), "{output}");

    let saved =
        super::super::read_plan_with_modules(&plan.path().join("plan"), None, Some(&plan_identity))
            .await
            .unwrap();
    let approved =
        super::super::approved_plan_with_modules(&saved, None, Some(&deploy_identity)).unwrap();
    fs::write(deploy.path().join("plan"), approved).unwrap();
    tofu(deploy.path(), init);
    tofu(
        deploy.path(),
        &["apply", "-input=false", "-no-color", "plan"],
    );
    assert_eq!(
        tofu(deploy.path(), &["output", "-raw", "versions"]).trim(),
        "12"
    );
}
