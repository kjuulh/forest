//! A real OpenTofu plan keeps an output's name and hides its value (#577).

use super::*;

#[tokio::test]
async fn a_plan_names_a_changed_output_without_its_value() {
    let _exe = TERRAFORM_EXE_LOCK.lock().await;
    require_terraform();
    let state = tempfile::tempdir().unwrap();
    let (root, dirs) = lay_out_config(&format!(
        r#"
terraform {{
  backend "local" {{
    path = "{}/terraform.tfstate"
  }}
}}

output "service_user" {{
  value = {{
    access_key = "plain-output-credential"
  }}
}}
"#,
        state.path().display()
    ));
    let logger = DestinationLogger::detached();
    let dest = destination_with(&[]);
    let (outputs, _) = plan_roots(&logger, &dest, &[], root.path(), &dirs, false)
        .await
        .expect("plan");
    let plan = &outputs[0].1;
    assert!(
        plan.contains("Changes to Outputs:\n  + service_user = (value hidden)"),
        "{plan}"
    );
    assert!(!plan.contains("plain-output-credential"), "{plan}");
}
