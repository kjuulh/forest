//! Core's two live databases and four dependent variables were never imported.
//! Keep them out of the managed graph, not out of the refresh of that graph.
use anyhow::{Context, ensure};
use serde::Deserialize;

use super::{Approval, Input};

pub(super) const DESTINATION: &str = "core-dev";
const SKIPPED: [&str; 6] = [
    "upstash_redis_database.product_insights_cache",
    "upstash_redis_database.software_spend_dashboard",
    "vercel_project_environment_variable.product_insights_kv_token",
    "vercel_project_environment_variable.product_insights_kv_url",
    "vercel_project_environment_variable.software_spend_dashboard_kv_token",
    "vercel_project_environment_variable.software_spend_dashboard_kv_url",
];

pub(super) fn skipped(address: &str) -> bool {
    SKIPPED.contains(&address.split('[').next().unwrap_or_default())
}

pub(super) fn check_seed(state: &str) -> anyhow::Result<()> {
    #[derive(Deserialize)]
    struct State<'a> {
        #[serde(borrow)]
        resources: Vec<Resource<'a>>,
    }
    #[derive(Deserialize)]
    struct Resource<'a> {
        module: Option<serde::de::IgnoredAny>,
        mode: &'a str,
        r#type: &'a str,
        name: &'a str,
    }
    let seed: State<'_> = serde_json::from_str(state)
        .ok()
        .context("invalid Core seed")?;
    for row in seed.resources {
        if row.module.is_none() && row.mode == "managed" {
            ensure!(
                !SKIPPED
                    .iter()
                    .any(|addr| addr.split_once('.') == Some((row.r#type, row.name))),
                "Core seed already manages an accepted skip"
            );
        }
    }
    Ok(())
}

pub(super) fn input(name: &str) -> Option<Input> {
    match name {
        "forest-iac-core-dev-plan" => Some(Input::Aws),
        "forest-vercel-core-dev-plan" => Some(Input::Vercel),
        "forest-algolia-core-dev-plan" => Some(Input::Algolia),
        "forest-core-dev-inputs-plan" => Some(Input::CoreInputs),
        _ => None,
    }
}

pub(super) fn check(a: &Approval) -> anyhow::Result<()> {
    ensure!(
        a.account_id == "115578597962"
            && a.environment == "dev"
            && !a.inputs.contains_key("manage_upstash")
            && a.inputs
                .get("ALGOLIA_APP_ID")
                .is_some_and(|id| !id.trim().is_empty())
            && a.versions.len() == 4
            && !a.changes.keys().any(|addr| skipped(addr)),
        "Core dev requires the approved account, all four reader grants and unmanaged Upstash"
    );
    check_private_metadata(a)
}

pub(super) fn check_private_metadata(a: &Approval) -> anyhow::Result<()> {
    ensure!(
        a.inputs.keys().all(|k| !matches!(
            k.as_str(),
            "e2e_test_password"
                | "linear_api_key"
                | "linear_webhook_secret"
                | "restore_data_dev_gateway_keys"
                | "incident_io_endpoint"
                | "vercel_api_token"
                | "VERCEL_API_TOKEN"
                | "algolia_api_key"
                | "ALGOLIA_API_KEY"
                | "algolia_app_id"
        ) && !k.starts_with("hubspot_linear_sync_")
            && !k.starts_with("upstash_")),
        "Core private inputs cannot come from destination metadata"
    );
    Ok(())
}

/// The immutable approval pins these non-secret inputs separately from the
/// exact live route metadata. Do not allow this file to override metadata,
/// inject provider credentials, or change another root's variables.
pub(super) fn check_public_projection(a: &Approval) -> anyhow::Result<()> {
    ensure!(
        a.core_public_inputs.is_empty() || super::core_destination(&a.destination),
        "only Core accepts a separate public input projection"
    );
    for (name, value) in &a.core_public_inputs {
        ensure!(
            !a.inputs.contains_key(name)
                && match name.as_str() {
                    "create_e2e_ec2_role" | "create_e2e_log_group" | "create_github_e2e_role" =>
                        value.is_boolean(),
                    "e2e_log_retention_days" => value.as_u64().is_some(),
                    "domain_prefix"
                    | "e2e_organization_id"
                    | "google_oauth_client_id"
                    | "restore_backup_vault_arn"
                    | "restore_github_artifacts_user_arn"
                    | "restore_github_oidc_provider_dev_arn"
                    | "restore_github_oidc_provider_prod_arn" => value.is_string(),
                    "vercel_backoffice_custom_environment" =>
                        a.destination == DESTINATION && value.is_string(),
                    "stripe_accounts" => string_list(value),
                    "allowed_notification_email_domains" | "s3_cors_allowed_origins" =>
                        a.destination == DESTINATION && string_list(value),
                    "restore_ecr_repository_urls" => value
                        .as_object()
                        .is_some_and(|map| map.values().all(serde_json::Value::is_string)),
                    "restore_vercel_projects" => value.as_object().is_some_and(|map| map
                        .values()
                        .all(|entry| {
                            entry.as_object().is_some_and(|fields| {
                                fields.len() == 1
                                    && fields.get("id").is_some_and(serde_json::Value::is_string)
                            })
                        })),
                    "secret_payload_versions" => value.as_object().is_some_and(|map| {
                        map.len() == 5
                            && [
                                "api_tracking_data_gateway",
                                "e2e_credentials",
                                "hubspot_linear_sync",
                                "product_insights",
                                "understory_agent_gateway",
                            ]
                            .iter()
                            .all(|key| {
                                map.get(*key)
                                    .and_then(serde_json::Value::as_u64)
                                    .is_some_and(|n| n > 0)
                            })
                    }),
                    "slack" => value.as_object().is_some_and(|map| {
                        map.len() == 4
                            && [
                                "alarm_p1_channel_id",
                                "alarm_p2_channel_id",
                                "alarm_understory_developer_platform_channel_id",
                                "workspace_name",
                            ]
                            .iter()
                            .all(|key| map.get(*key).is_some_and(serde_json::Value::is_string))
                    }),
                    _ => false,
                },
            "unapproved Core public input projection"
        );
    }
    Ok(())
}

fn string_list(value: &serde_json::Value) -> bool {
    value
        .as_array()
        .is_some_and(|values| values.iter().all(serde_json::Value::is_string))
}

// Only the approved application variables may enter this file.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PrivateInputs {
    e2e_test_password: String,
    linear_api_key: String,
    linear_webhook_secret: String,
    hubspot_linear_sync_access_token: String,
    hubspot_linear_sync_client_secret: String,
    hubspot_linear_sync_linear_api_key: String,
    restore_data_dev_gateway_keys: GatewayKeys,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GatewayKeys {
    understory_agent_gateway_key: String,
    api_tracking_data_gateway_key: String,
}

pub(super) fn validate_inputs(value: &str) -> anyhow::Result<()> {
    let vars: PrivateInputs = serde_json::from_str(value)
        .ok()
        .context("invalid Core preview inputs")?;
    ensure!(
        [
            vars.e2e_test_password,
            vars.linear_api_key,
            vars.linear_webhook_secret,
            vars.hubspot_linear_sync_access_token,
            vars.hubspot_linear_sync_client_secret,
            vars.hubspot_linear_sync_linear_api_key,
            vars.restore_data_dev_gateway_keys
                .understory_agent_gateway_key,
            vars.restore_data_dev_gateway_keys
                .api_tracking_data_gateway_key,
        ]
        .iter()
        .all(|s| !s.trim().is_empty()),
        "empty Core preview input"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ports::terraform::reader::{
        digest,
        tests::{approval, report},
    };
    use serde_json::json;

    fn core() -> Approval {
        let mut a = approval();
        a.destination = DESTINATION.into();
        a.account_id = "115578597962".into();
        a.inputs
            .insert("aws_account_id".into(), a.account_id.clone());
        a.inputs.insert("ALGOLIA_APP_ID".into(), "app".into());
        a.versions = [
            "forest-iac-core-dev-plan",
            "forest-vercel-core-dev-plan",
            "forest-algolia-core-dev-plan",
            "forest-core-dev-inputs-plan",
        ]
        .into_iter()
        .map(|name| (name.into(), 1))
        .collect();
        a
    }

    #[test]
    fn core_public_projection_cannot_override_metadata_or_deliver_private_inputs() {
        let mut a = core();
        a.core_public_inputs
            .insert("stripe_accounts".into(), json!(["dk", "es"]));
        a.core_public_inputs.insert(
            "vercel_backoffice_custom_environment".into(),
            json!("dev-public"),
        );
        a.check_policy().unwrap();

        for (key, value) in [
            ("aws_account_id", json!("another-account")),
            ("e2e_test_password", json!("private")),
            ("incident_io_endpoint", json!("private")),
            (
                "slack",
                json!({"workspace_name":"public","token":"private"}),
            ),
            ("stripe_accounts", json!([{"token":"private"}])),
        ] {
            let mut bad = core();
            bad.core_public_inputs.insert(key.into(), value);
            assert!(bad.check_policy().is_err());
        }
        let mut not_core = approval();
        not_core.core_public_inputs = a.core_public_inputs;
        assert!(not_core.check_policy().is_err());
    }

    #[test]
    fn core_refuses_an_upstash_switch_or_credentials_and_requires_its_own_grants() {
        let mut a = core();
        a.check_policy().unwrap();
        for key in ["manage_upstash", "upstash_email", "upstash_api_key"] {
            a.inputs.insert(key.into(), "unexpected".into());
            assert!(a.check_policy().is_err());
            a.inputs.remove(key);
        }
        a.inputs.remove("ALGOLIA_APP_ID");
        assert!(a.check_policy().is_err());
        for vendor in ["vercel", "algolia"] {
            let mut a = core();
            let plan = format!("forest-{vendor}-core-dev-plan");
            a.versions.remove(&plan);
            assert!(a.check_policy().is_err());
            let writer = format!("forest-{vendor}-core-dev-apply");
            assert!(super::super::reserved(&writer) && super::super::reserved(&plan));
            a.versions.insert(writer, 1);
            assert!(a.check_policy().is_err());
            assert!(approval().input(&plan).is_none());
        }
        let mut a = core();
        a.inputs
            .insert("linear_webhook_secret".into(), "unexpected".into());
        assert!(a.check_policy().is_err());
    }

    #[test]
    fn provider_inputs_reach_only_the_plan_provider_environment() {
        let a = core();
        let mut cmd = tokio::process::Command::new("tofu");
        a.plan_inputs(&mut cmd);
        for (name, value) in [
            ("forest-vercel-core-dev-plan", "v"),
            ("forest-algolia-core-dev-plan", "a"),
        ] {
            let grant = super::super::Grant {
                organisation: a.organisation.clone(),
                destination: a.destination.clone(),
                name: name.into(),
                version: 1,
                input: a.input(name).unwrap(),
                workspace: Default::default(),
            };
            grant.inject(&mut cmd, value).unwrap();
        }
        let env: std::collections::BTreeMap<_, _> = cmd
            .as_std()
            .get_envs()
            .map(|(key, value)| (key.to_str().unwrap(), value.unwrap().to_str().unwrap()))
            .collect();
        assert_eq!(env["ALGOLIA_API_KEY"], "a");
        assert_eq!(env["VERCEL_API_TOKEN"], "v");
        assert_eq!(env["ALGOLIA_APP_ID"], "app");
        assert!(
            !env.keys()
                .any(|key| key.starts_with("TF_VAR_ALGOLIA") || key.starts_with("TF_VAR_VERCEL"))
        );
        assert_eq!(cmd.as_std().get_args().count(), 0);
    }

    #[test]
    fn even_a_matching_inventory_cannot_adopt_or_delete_a_skipped_object() {
        let mut a = core();
        let mut plan = report();
        let result = a.compare(plan.to_string().as_bytes()).unwrap();
        assert!(result.contains("6 accepted skips"));
        for base in SKIPPED {
            for address in [base.to_owned(), format!("{base}[0]")] {
                a.inventory_sha256 = digest(address.as_bytes());
                plan["resource_changes"][0]["address"] = json!(address);
                for action in ["no-op", "create", "delete", "forget"] {
                    a.changes.clear();
                    if action != "no-op" {
                        a.changes.insert(address.clone(), vec![action.into()]);
                        assert!(a.check_policy().is_err());
                    }
                    plan["resource_changes"][0]["change"]["actions"] = json!([action]);
                    assert!(a.compare(plan.to_string().as_bytes()).is_err());
                }
            }
        }
        a.changes.clear();
        plan["resource_changes"][0]["address"] = json!("algolia_index.backoffice");
        plan["resource_changes"][0]["change"]["actions"] = json!(["no-op"]);
        a.inventory_sha256 = digest(b"algolia_index.backoffice");
        assert!(a.compare(plan.to_string().as_bytes()).is_ok());
    }

    #[test]
    fn a_previously_imported_skip_cannot_be_forgotten_by_a_removed_block() {
        for address in SKIPPED {
            let (kind, name) = address.split_once('.').unwrap();
            let seed = json!({"resources":[{"type":kind,"name":name,"mode":"managed","instances":[{"index_key":0}]}]});
            assert!(check_seed(&seed.to_string()).is_err());
        }
        check_seed(
            r#"{"resources":[
                {"type":"algolia_index","name":"backoffice","mode":"managed"},
                {"module":"module.ai_visibility_gateway_integration[\"backoffice.v1.VisibilityService\"]","mode":"managed","type":"aws_lambda_permission","name":"this"}
            ]}"#,
        )
        .unwrap();
    }

    #[test]
    fn private_file_cannot_override_the_skip_or_role() {
        let mut vars = json!({
            "e2e_test_password":"a", "linear_api_key":"b", "linear_webhook_secret":"c",
            "hubspot_linear_sync_access_token":"d", "hubspot_linear_sync_client_secret":"e",
            "hubspot_linear_sync_linear_api_key":"f",
            "restore_data_dev_gateway_keys":{"understory_agent_gateway_key":"g", "api_tracking_data_gateway_key":"h"}
        });
        validate_inputs(&vars.to_string()).unwrap();
        for key in ["manage_upstash", "forest_role_arn"] {
            vars[key] = json!("invalid");
            assert!(validate_inputs(&vars.to_string()).is_err());
            vars.as_object_mut().unwrap().remove(key);
        }
        vars["restore_data_dev_gateway_keys"]["api_tracking_data_gateway_key"] = json!("");
        assert!(validate_inputs(&vars.to_string()).is_err());
    }
}
