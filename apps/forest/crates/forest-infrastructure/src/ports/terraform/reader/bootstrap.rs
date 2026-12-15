//! Bootstrap roots have no single default account. Only their plan-time
//! provider aliases may consume the independently reviewed role map.
use std::{collections::BTreeMap, fmt};

use forest_domain::native_route::bootstrap::{ACCOUNTS, Root, Target};
use serde::{Deserialize, Deserializer, de};

use super::Approval;

#[derive(PartialEq, serde::Serialize)]
pub(super) struct Roles(BTreeMap<String, String>);

impl<'de> Deserialize<'de> for Roles {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Unique;
        impl<'de> de::Visitor<'de> for Unique {
            type Value = Roles;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("one plan role per bootstrap account")
            }

            fn visit_map<M: de::MapAccess<'de>>(self, mut map: M) -> Result<Roles, M::Error> {
                let mut roles = BTreeMap::new();
                while let Some((id, arn)) = map.next_entry::<String, String>()? {
                    if !ACCOUNTS.contains(&id.as_str()) || roles.insert(id, arn).is_some() {
                        return Err(de::Error::custom("unknown or repeated bootstrap account"));
                    }
                }
                if roles.len() != ACCOUNTS.len() {
                    return Err(de::Error::custom("missing bootstrap account"));
                }
                Ok(Roles(roles))
            }
        }
        d.deserialize_map(Unique)
    }
}

impl Roles {
    pub(super) fn json(&self) -> String {
        serde_json::to_string(self).expect("string map is JSON")
    }
}

fn single_account(a: &Approval) -> bool {
    a.plan_role_arns.is_none()
        && a.bootstrap_outputs_sha256.is_none()
        && a.account_id.len() == 12
        && a.account_id.bytes().all(|b| b.is_ascii_digit())
        && a.inputs.get("aws_account_id") == Some(&a.account_id)
}

pub(super) fn valid_target(a: &Approval) -> bool {
    let Some(root) = Root::named(&a.destination) else {
        return single_account(a);
    };
    let Some(roles) = &a.plan_role_arns else {
        return false;
    };
    let Some(outputs) = &a.bootstrap_outputs_sha256 else {
        return false;
    };
    a.account_id.is_empty()
        && a.modules.is_none()
        && root.permits_preview(Target {
            organisation: &a.organisation,
            project: a.project_id,
            environment: &a.environment,
            grants: a.versions.len(),
            outputs,
            roles: &roles.0,
            inputs: &a.inputs,
        })
}

#[cfg(test)]
pub(super) mod tests {
    use super::super::tests::{approval, report};
    use super::*;
    use serde_json::json;
    use tokio::process::Command;

    pub(in super::super) fn example(root: &str) -> Approval {
        let mut a = approval();
        let (id, name) = if root == "aws" {
            ("126141eb-3cdf-4ce0-98b2-850a97c94311", "Aws")
        } else {
            ("e1b04dc8-4cb9-454c-8919-0e25824cfee8", "IamCore")
        };
        a.organisation = "understory".into();
        a.project_id = id.parse().unwrap();
        a.destination = root.into();
        a.environment = root.into();
        a.account_id.clear();
        a.inputs.clear();
        a.inputs
            .insert("terraform_lock_file".into(), "require".into());
        a.inputs.insert("aws_region".into(), "eu-west-1".into());
        if root == "iam-core" {
            a.inputs
                .insert("management_account_id".into(), "468540024576".into());
            a.inputs
                .insert("legacy_tfc_oidc_thumbprint".into(), "b".repeat(40));
        }
        a.bootstrap_outputs_sha256 = Some("a".repeat(64));
        a.versions = BTreeMap::from([(format!("forest-iac-{root}-plan"), 1)]);
        a.plan_role_arns = Some(Roles(
            ACCOUNTS
                .into_iter()
                .map(|id| {
                    (
                        id.to_owned(),
                        format!("arn:aws:iam::{id}:role/ForestNative{name}Plan"),
                    )
                })
                .collect(),
        ));
        a
    }

    #[test]
    fn only_the_complete_plan_map_reaches_the_provider_input() {
        for root in ["aws", "iam-core"] {
            let mut a = example(root);
            let wire = serde_json::to_vec(&a).unwrap();
            let decoded: Approval = serde_json::from_slice(&wire).unwrap();
            decoded.check_policy().unwrap();
            let mut cmd = Command::new("tofu");
            decoded.plan_inputs(&mut cmd);
            let vars: BTreeMap<_, _> = cmd
                .as_std()
                .get_envs()
                .map(|(k, v)| (k.to_str().unwrap(), v.unwrap().to_str().unwrap()))
                .collect();
            assert_eq!(
                vars["TF_VAR_forest_role_arns"],
                a.plan_role_arns.as_ref().unwrap().json()
            );
            assert!(!vars.contains_key("TF_VAR_forest_role_arn"));
            for key in [
                "forest_role_arn",
                "forest_role_arns",
                "aws_account_id",
                "aws_profile",
            ] {
                a.inputs.insert(key.into(), "override".into());
                assert!(a.check_policy().is_err());
                a.inputs.remove(key);
            }
            for bad in [
                "arn:aws:iam::115578597962:role/ForestNativeAwsApply",
                "arn:aws:iam::189949407637:role/ForestNativeAwsPlan",
                "arn:aws:iam::115578597962:role/path/ForestNativeIamCorePlan",
            ] {
                a.plan_role_arns
                    .as_mut()
                    .unwrap()
                    .0
                    .insert(ACCOUNTS[0].into(), bad.into());
                assert!(a.check_policy().is_err());
            }
            a.plan_role_arns = None;
            assert!(a.check_policy().is_err());
        }
    }

    #[test]
    fn a_repeated_missing_or_foreign_account_cannot_replace_a_reviewed_alias() {
        let mut roles = example("aws").plan_role_arns.unwrap();
        let repeated = format!("{{\"{}\":\"other\",{}", ACCOUNTS[0], &roles.json()[1..]);
        assert!(serde_json::from_str::<Roles>(&repeated).is_err());
        roles.0.remove(ACCOUNTS[0]);
        assert!(serde_json::from_str::<Roles>(&roles.json()).is_err());
        roles.0.insert("111111111111".into(), "other".into());
        assert!(serde_json::from_str::<Roles>(&roles.json()).is_err());
    }

    #[test]
    fn iam_outputs_are_compared_by_exact_action_without_publishing_values() {
        let mut plan = report();
        let mut a = example("iam-core");
        let change = json!({"actions":["update"],"after":"not-public"});
        let mut rows = Vec::new();
        for name in ["data_analyst_user".to_string(), "user_details".to_string()]
            .into_iter()
            .chain((0..18).map(|i| format!("z{i:02}")))
        {
            let action = if name.starts_with('z') {
                "no-op"
            } else {
                "update"
            };
            plan["output_changes"][&name] = json!({"actions":[action],"after":"not-public"});
            plan["planned_values"]["outputs"][&name] =
                json!({"sensitive":true,"type":"string","value":"not-public"});
            rows.push(json!({"actions":[action],"name":name,"sensitive":true,"type":"string"}));
        }
        a.bootstrap_outputs_sha256 =
            Some(super::super::digest(&serde_json::to_vec(&rows).unwrap()));
        let result = a.compare(plan.to_string().as_bytes()).unwrap();
        assert!(result.contains("data_analyst_user, user_details"));
        assert!(!result.contains("not-public"));
        assert!(example("aws").compare(plan.to_string().as_bytes()).is_err());
        let mut missing = plan.clone();
        missing.as_object_mut().unwrap().remove("output_changes");
        assert!(
            example("aws")
                .compare(missing.to_string().as_bytes())
                .is_err()
        );
        let duplicate = plan.to_string().replacen(
            "\"output_changes\":{",
            "\"output_changes\":{\"user_details\":{\"actions\":[\"update\"]},",
            1,
        );
        assert!(a.compare(duplicate.as_bytes()).is_err());
        let mut wrong = plan.clone();
        wrong["planned_values"]["outputs"]["user_details"]["sensitive"] = json!(false);
        assert!(a.compare(wrong.to_string().as_bytes()).is_err());
        plan["output_changes"]["extra"] = change;
        assert!(a.compare(plan.to_string().as_bytes()).is_err());
        plan["output_changes"]
            .as_object_mut()
            .unwrap()
            .remove("extra");
        plan["output_changes"]["user_details"]["actions"] = json!(["create"]);
        assert!(a.compare(plan.to_string().as_bytes()).is_err());
        plan["output_changes"]
            .as_object_mut()
            .unwrap()
            .remove("user_details");
        assert!(a.compare(plan.to_string().as_bytes()).is_err());
    }
}
