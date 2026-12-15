use super::*;

fn tree(paths: &[&str]) -> Tree {
    let mut tree = Tree(BTreeMap::new());
    for &path in paths {
        tree.0.insert(
            path.into(),
            Entry {
                mode: 0o100644,
                oid: "blob".into(),
            },
        );
    }
    tree
}

fn selected<'a>(
    tree: &'a Tree,
    includes: &[String],
    excludes: &[String],
    adoption: bool,
) -> Vec<&'a str> {
    tree.selection(includes, excludes, adoption)
        .unwrap()
        .into_iter()
        .map(|(path, _)| path)
        .collect()
}

#[test]
fn zip_assets_require_one_explicit_safe_non_executable_blob() {
    let path = "data/collector.zip";
    let mut tree = tree(&[
        "main.tf",
        ".terraform.lock.hcl",
        "data/main.tf",
        path,
        "data/spare.zip",
        "data/*.zip",
        "data/payload.bin",
        "data/archive.tar.gz",
        "data/config.tfstate.zip",
    ]);
    for adoption in [true, false] {
        assert_eq!(
            selected(&tree, &[], &[], adoption),
            [".terraform.lock.hcl", "data/main.tf", "main.tf"]
        );
        assert_eq!(
            selected(&tree, &[path.into()], &[], adoption),
            [".terraform.lock.hcl", path, "data/main.tf", "main.tf"]
        );
    }
    for name in [
        "data/*.zip",
        "data/payload.bin",
        "data/archive.tar.gz",
        "data/config.tfstate.zip",
        "missing.zip",
    ] {
        assert!(tree.selection(&[name.into()], &[], false).is_err());
    }
    assert!(
        tree.selection(&[path.into(), path.into()], &[], false)
            .is_err()
    );
    assert!(
        tree.selection(&[path.into()], &["data".into()], false)
            .is_err()
    );
    tree.0.get_mut(path).unwrap().mode = 0o100755;
    assert!(tree.selection(&[path.into()], &[], false).is_err());
}

#[test]
fn scripts_require_exact_includes_and_do_not_enable_other_executables() {
    let mut tree = tree(&[
        "main.tf",
        ".terraform.lock.hcl",
        "init.tftpl",
        "templates/userdata.sh",
        "scripts/check.sh",
        "scripts/bootstrap.sh",
        "scripts/other.tpl",
        "secure/hidden.sh",
    ]);
    for (path, entry) in &mut tree.0 {
        if path.starts_with("scripts/") || path.starts_with("secure/") {
            entry.mode = 0o100755;
        }
    }
    assert_eq!(
        selected(&tree, &[], &[], false),
        [".terraform.lock.hcl", "init.tftpl", "main.tf"]
    );
    let includes = ["templates/userdata.sh".into(), "scripts/check.sh".into()];
    assert_eq!(
        selected(&tree, &includes, &[], false),
        [
            ".terraform.lock.hcl",
            "init.tftpl",
            "main.tf",
            "scripts/check.sh",
            "templates/userdata.sh"
        ]
    );
    for name in [
        "scripts/*.sh",
        "scripts/other.tpl",
        "secure/hidden.sh",
        "missing.sh",
    ] {
        assert!(
            tree.selection(&[name.into()], &[], false).is_err(),
            "{name}"
        );
    }
}

#[test]
fn includes_cannot_restore_excluded_files_or_replace_metadata() {
    for name in [
        ".env",
        "dev.tfvars.json",
        "x.tfstate.backup",
        "x.tfplan",
        "secure/key.json",
        "restore/test.json",
        "restore_imports_secret.tf",
        "restore_override.tf",
        "restore_backend_override.tf",
        "../outside.txt",
        "modules/.terraform/x.tf",
        "/abs.txt",
        "files/key.pem",
        "modules/a/config.tofu.json",
    ] {
        let tree = tree(&["main.tf", ".terraform.lock.hcl", name]);
        assert!(tree.selection(&[name.into()], &[], true).is_err(), "{name}");
    }
    let tree = tree(&["main.tf", ".terraform.lock.hcl", "child/forest/config.json"]);
    assert!(tree.selection(&[], &[], true).is_err());
}

#[test]
fn adoption_omits_recovery_files_and_test_fixtures_but_keeps_module_overrides() {
    for name in [
        "restore/testdata/empty_root/properties.tf",
        "restore_imports_secret.tf",
        "restore_override.tf",
        "restore_backend_override.tf",
    ] {
        let tree = tree(&["main.tf", ".terraform.lock.hcl", name]);
        assert!(tree.selection(&[], &[], false).is_err(), "{name}");
        assert_eq!(
            selected(&tree, &[], &[], true),
            [".terraform.lock.hcl", "main.tf"]
        );
    }
    let tree = tree(&[
        "main.tf",
        ".terraform.lock.hcl",
        "modules/a/config.tofu.json",
        "modules/a/restore_lifecycle_override.tf",
        "restore_lifecycle_override.tf",
        "restore_opentofu_override.tf",
        "files/test.yaml",
        "modules/.terraform/x.tf",
        ".terraform/modules/example/main.tf",
    ]);
    assert_eq!(
        selected(&tree, &["files/test.yaml".into()], &[], true),
        [
            ".terraform.lock.hcl",
            "files/test.yaml",
            "main.tf",
            "modules/a/config.tofu.json",
            "modules/a/restore_lifecycle_override.tf",
            "restore_lifecycle_override.tf",
            "restore_opentofu_override.tf"
        ]
    );
}

#[test]
fn unsafe_configuration_is_not_silently_omitted_even_during_adoption() {
    for path in [
        ".hidden/backend.tf",
        "secure/backend.tf.json",
        "restore/child/backend.tofu",
        "restore/testdata-other/backend.tf",
        "module/restore/testdata/backend.tf",
        "module/.hidden/backend.tofu.json",
        ".terraform-old/backend.tf",
        ".hidden.tf",
        "restore_imports/archive/backend.tf",
        "modules/restore_imports.tf",
    ] {
        let tree = tree(&["main.tf", ".terraform.lock.hcl", path]);
        for adoption in [false, true] {
            let error = tree.selection(&[], &[], adoption).unwrap_err();
            assert!(error.to_string().contains(path), "{error}");
        }
    }
}

#[test]
fn override_alone_is_not_a_root_module() {
    let tree = tree(&[
        ".terraform.lock.hcl",
        "override.tf",
        "forest_override.tofu.json",
        "child/main.tf",
    ]);
    assert!(tree.selection(&[], &[], false).is_err());
}

#[test]
fn only_explicit_directory_trees_leave_the_bundle() {
    let tree = tree(&[
        ".terraform.lock.hcl",
        "main.tf",
        "modules/app/main.tf",
        "other/dev/backend.tf",
        "other/dev/.terraform.lock.hcl",
        "other/dev/modules/a/main.tofu.json",
        "other/dev/script.sh",
        "other/dev/asset.tftpl",
        "other/dev-two/main.tf",
        "other/prod/main.tf",
    ]);
    let excluded = ["other/dev".into()];
    assert_eq!(
        selected(&tree, &[], &excluded, false),
        [
            ".terraform.lock.hcl",
            "main.tf",
            "modules/app/main.tf",
            "other/dev-two/main.tf",
            "other/prod/main.tf"
        ]
    );
    assert!(
        tree.selection(&["other/dev/script.sh".into()], &excluded, true)
            .is_err()
    );
}

#[test]
fn excludes_require_exact_nonoverlapping_directories_with_configuration() {
    let tree = tree(&[
        "main.tf",
        ".terraform.lock.hcl",
        "other/dev/backend.tf",
        "other/dev/modules/config.tf",
    ]);
    for path in [
        "",
        ".",
        "..",
        "/other",
        "other/",
        "other//dev",
        "other/*",
        "other/../other",
        "other/missing",
        "main.tf",
        "other/dev/backend.tf",
    ] {
        assert!(
            tree.selection(&[], &[path.into()], false).is_err(),
            "{path:?}"
        );
    }
    for other in ["other/dev", "other", "other/dev/modules"] {
        assert!(
            tree.selection(&[], &[other.into(), "other/dev".into()], false)
                .is_err()
        );
    }
}
