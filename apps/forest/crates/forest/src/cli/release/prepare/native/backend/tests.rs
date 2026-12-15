use super::Backends;

const HTTP: &str = "terraform {\n backend \"http\" {}\n}";
const JSON_HTTP: &str = r#"{"terraform":{"backend":{"http":{}}}}"#;

#[test]
fn a_labelled_terraform_block_cannot_supply_the_http_backend() {
    let mut backends = Backends::default();
    let labelled = "terraform \"named\" {\n backend \"http\" {}\n}";
    assert!(backends.inspect("main.tf", labelled).is_err());
    assert!(backends.require_http().is_err());
    backends.inspect("backend.tf", HTTP).unwrap();
    backends.require_http().unwrap();
}

#[test]
fn legacy_backends_require_a_real_override_not_a_second_base_file() {
    let mut b = Backends::default();
    b.inspect("main.tf", "terraform {\n cloud {}\n}").unwrap();
    assert!(b.require_http().is_err());
    b.inspect("forest_override.tf", HTTP).unwrap();
    b.require_http().unwrap();
    assert!(b.inspect("another_override.tf.json", JSON_HTTP).is_err());

    let mut b = Backends::default();
    b.inspect("main.tf", "terraform {\n backend \"remote\" {}\n}")
        .unwrap();
    b.inspect("extra.tf", HTTP).unwrap();
    assert!(b.require_http().is_err());
}

#[test]
fn a_backend_free_tofu_file_cannot_hide_the_only_http_backend() {
    for (first, second) in [
        (("main.tf", HTTP), ("main.tofu", "")),
        (
            ("override.tf.json", JSON_HTTP),
            ("override.tofu.json", "{}"),
        ),
        (("forest_override.tofu", ""), ("forest_override.tf", HTTP)),
        (("module/a.tofu.json", "{}"), ("module/a.tf.json", "{}")),
    ] {
        let mut b = Backends::default();
        b.inspect(first.0, first.1).unwrap();
        assert!(b.inspect(second.0, second.1).is_err(), "{}", second.0);
    }
}

#[test]
fn different_formats_and_module_directories_are_not_shadow_pairs() {
    let mut b = Backends::default();
    b.inspect("main.tf", HTTP).unwrap();
    b.inspect("main.tofu.json", "{}").unwrap();
    b.inspect("child/main.tofu", "").unwrap();
    b.require_http().unwrap();
}

#[test]
fn an_override_can_replace_a_literal_remote_or_cloud_workspace() {
    for (kind, selector) in [
        (r#"backend "remote""#, r#"name = "production""#),
        (r#"backend "remote""#, r#"prefix = "service-""#),
        ("cloud", r#"name = "production""#),
        ("cloud", r#"tags = ["service", "production"]"#),
    ] {
        let text = format!(
            "terraform {{\n {kind} {{\n organization = \"example\"\n workspaces {{ {selector} }}\n }}\n}}"
        );
        let mut b = Backends::default();
        b.inspect("main.tf", &text).unwrap();
        b.inspect("forest_override.tf", HTTP).unwrap();
        b.require_http().unwrap();
    }
}

#[test]
fn a_migration_cannot_carry_extra_or_dynamic_workspace_configuration() {
    for body in [
        "workspaces {}",
        "workspaces \"label\" { name = \"x\" }",
        "workspaces {\n name = \"x\"\n token = \"other\"\n}",
        "workspaces {\n name = \"x\"\n nested {}\n}",
        "workspaces {\n name = \"x\"\n prefix = \"x-\"\n}",
        "workspaces { name = \"x\" }\nworkspaces { name = \"y\" }",
        "workspaces { name = var.workspace }",
        "workspaces { name = \"${var.workspace}\" }",
        "workspaces { name = \"\" }",
        "organization = var.org",
    ] {
        let text = format!("terraform {{\n backend \"remote\" {{\n {body}\n }}\n}}");
        assert!(
            Backends::default().inspect("main.tf", &text).is_err(),
            "{body}"
        );
    }
}

#[test]
fn cloud_and_remote_selectors_are_not_interchangeable() {
    for (kind, selector) in [
        (r#"backend "remote""#, r#"tags = ["x"]"#),
        (r#"backend "cloud""#, r#"name = "x""#),
        ("cloud", r#"prefix = "x-""#),
        ("cloud", "tags = []"),
        ("cloud", "tags = [var.tag]"),
        ("cloud", "tags = [\"x\"]\n name = \"x\""),
    ] {
        let text = format!("terraform {{\n {kind} {{\n workspaces {{\n {selector}\n }}\n }}\n}}");
        assert!(
            Backends::default().inspect("main.tf", &text).is_err(),
            "{selector}"
        );
    }
}

#[test]
fn historical_imports_are_reported_by_file_without_ids() {
    let mut b = Backends::default();
    b.inspect(
        "properties.tf",
        "import {\n to = example.a\n id = \"old\"\n}",
    )
    .unwrap();
    b.inspect("legacy.tf.json", r#"{"import":[{"id":"old"}]}"#)
        .unwrap();
    assert_eq!(b.import_files, ["properties.tf", "legacy.tf.json"]);
}

#[test]
fn recovery_artifacts_must_not_be_runnable_inputs() {
    for text in [
        "terraform {\n backend \"local\" {}\n}",
        "terraform {\n backend \"http\" { address = \"x\" }\n}",
        "import {}",
        "resource \"a\" \"b\" {\n lifecycle { ignore_changes = all }\n}",
        "resource \"a\" \"b\" {\n lifecycle { ignore_changes = (all) }\n}",
        "resource \"a\" \"b\" {\n lifecycle { ignore_changes = [\"*\"] }\n}",
    ] {
        assert!(
            Backends::default()
                .inspect("restore_override.tf", text)
                .is_err()
        );
    }
    Backends::default()
        .inspect(
            "restore_lifecycle_override.tf",
            "resource \"a\" \"b\" {\n lifecycle { ignore_changes = [tags] }\n}",
        )
        .unwrap();
}
