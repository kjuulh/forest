//! Plans and applies as OpenTofu prints them, with their output values hidden.

use super::*;

const PLAN: &str = r#"  # aws_iam_user.analyst will be updated in-place
  ~ resource "aws_iam_user" "analyst" {
        id   = "analyst"
      ~ path = "/" -> "/service/"
    }

Plan: 2 to add, 18 to change, 1 to destroy.

Changes to Outputs:
  ~ data_analyst_user                              = {
      ~ access_key_id     = null -> "EXAMPLE-ACCESS-KEY-ID"
        name              = "DataAnalystServiceUser"
      ~ secret_access_key = null -> "wcBMA-ENCRYPTED-BLOB"
        # (2 unchanged attributes hidden)
    }
  + notes                                          = <<-EOT
        first SECRET line

        second SECRET line
    EOT
  - retired                                        = "OLD-SECRET" -> null
  ~ user_details                                   = (sensitive value)
  # (3 unchanged outputs hidden)

Warning: Value derived from a deprecated source

  on main.tf line 133:
 133:   for_each = aws_iam_role.writer
"#;

#[test]
fn a_plan_names_the_outputs_that_change_and_shows_no_value() {
    let shown = hide(PLAN);
    for secret in ["EXAMPLE-ACCESS", "ENCRYPTED", "SECRET", "DataAnalystServiceUser"] {
        assert!(!shown.contains(secret), "{secret} survived:\n{shown}");
    }
    assert!(shown.contains(
        "Changes to Outputs:\n  ~ data_analyst_user                              = (value hidden)\n  + notes                                          = (value hidden)\n  - retired                                        = (value hidden)\n  ~ user_details                                   = (sensitive value)\n  # (3 unchanged outputs hidden)\n\nWarning: Value derived from a deprecated source\n"
    ));
}

#[test]
fn resource_changes_and_diagnostics_around_the_outputs_are_untouched() {
    let shown = hide(PLAN);
    let (before, _) = PLAN.split_once("Changes to Outputs:").unwrap();
    let (_, after) = PLAN.split_once("Warning:").unwrap();
    assert!(shown.starts_with(before));
    assert!(shown.ends_with(after));
}

const APPLY: &str = r#"aws_iam_user.analyst: Modifications complete after 1s [id=analyst]

Apply complete! Resources: 2 added, 18 changed, 1 destroyed.

Outputs:

aws_accounts = {
  "data" = "111111111111"
  "nested" = {
    "role" = "arn:aws:iam::111111111111:role/SECRET"
  }
}
cost_role_arn = "arn:aws:iam::222222222222:role/SECRET"
motd = <<EOT
SECRET at column zero
Outputs:
also = "SECRET"

EOT
policies = [
  <<-EOT
  {"Statement": "SECRET"}
  EOT,
]
user_details = <sensitive>
"#;

#[test]
fn an_apply_lists_its_outputs_by_name_only() {
    assert_eq!(
        hide(APPLY),
        "aws_iam_user.analyst: Modifications complete after 1s [id=analyst]\n\nApply complete! Resources: 2 added, 18 changed, 1 destroyed.\n\nOutputs:\n\naws_accounts = (value hidden)\ncost_role_arn = (value hidden)\nmotd = (value hidden)\npolicies = (value hidden)\nuser_details = <sensitive>\n"
    );
}

#[test]
fn the_log_continues_after_the_outputs_of_one_root() {
    let log = format!("{APPLY}forest: applying the next root\n\nInitializing the backend...\n");
    let shown = hide(&log);
    assert!(shown.ends_with(
        "user_details = <sensitive>\nforest: applying the next root\n\nInitializing the backend...\n"
    ));
}

#[test]
fn hiding_again_changes_nothing() {
    for text in [PLAN, APPLY] {
        let once = hide(text);
        assert_eq!(hide(&once), once);
    }
}

#[test]
fn output_without_an_outputs_section_is_returned_as_it_was() {
    for text in [
        "No changes. Your infrastructure matches the configuration.",
        "  ~ name = \"a\" -> \"b\"\n\nPlan: 0 to add, 1 to change, 0 to destroy.\n",
        "",
    ] {
        assert_eq!(hide(text), text);
    }
}
