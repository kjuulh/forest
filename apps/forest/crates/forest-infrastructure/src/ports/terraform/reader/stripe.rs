use anyhow::ensure;
use serde::Deserialize;
use uuid::Uuid;

use super::{Approval, Input};

const PROJECT_ID: Uuid = Uuid::from_u128(0x8c30e306_a76b_49ef_9508_70ca97db2a9b);
const INVENTORY: &str = "2729acc732dc9154486b5f3d11104d61b5ac06e9e7757987b80374aabce8e17b";

#[derive(Clone, Copy)]
pub(super) enum Mode {
    Test,
    Live,
}

impl Mode {
    pub(super) fn for_destination(destination: &str) -> Option<Self> {
        match destination {
            "stripe-dev" => Some(Self::Test),
            "stripe-prod" => Some(Self::Live),
            _ => None,
        }
    }

    fn grants(self) -> [(&'static str, Input); 2] {
        let (dk, es) = match self {
            Self::Test => (
                "forest-stripe-dk-stripe-dev-plan",
                "forest-stripe-es-stripe-dev-plan",
            ),
            Self::Live => (
                "forest-stripe-dk-stripe-prod-plan",
                "forest-stripe-es-stripe-prod-plan",
            ),
        };
        [
            (dk, Input::Stripe("stripe_api_key_dk")),
            (es, Input::Stripe("stripe_api_key_es")),
        ]
    }

    pub(super) fn input(self, name: &str) -> Option<Input> {
        self.grants()
            .into_iter()
            .find_map(|(allowed, input)| (allowed == name).then_some(input))
    }

    pub(super) fn accepts_key(self, value: &str) -> bool {
        let prefix: &[&str] = match self {
            Self::Test => &["sk_test_", "rk_test_"],
            Self::Live => &["rk_live_"],
        };
        prefix.iter().any(|prefix| {
            value.strip_prefix(prefix).is_some_and(|suffix| {
                !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_alphanumeric())
            })
        })
    }

    pub(super) fn reviewed_permissions(self) -> &'static str {
        match self {
            Self::Test => "test-mode-write-capable-accepted",
            Self::Live => "read-only",
        }
    }

    pub(super) fn check(self, a: &Approval) -> anyhow::Result<()> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Portals<'a> {
            default: &'a str,
            no_cancellation: &'a str,
        }
        let (env, default, no_cancellation) = match self {
            Self::Test => (
                "dev",
                "bpc_1QA4aoK41TAB8L2XenBYH27y",
                "bpc_1SMb8DK41TAB8L2XXI1SNfui",
            ),
            Self::Live => (
                "prod",
                "bpc_1SEXcDK41TAB8L2XgU23VAy1",
                "bpc_1SMb5nK41TAB8L2Xpr8QweCm",
            ),
        };
        let portals = a
            .inputs
            .get("dk_portal_configuration_ids")
            .and_then(|value| serde_json::from_str::<Portals<'_>>(value).ok());
        ensure!(
            a.organisation == "understory"
                && a.project_id == PROJECT_ID
                && a.environment == a.destination
                && a.state_id == format!("{}.{}", a.destination, PROJECT_ID)
                && a.account_id.is_empty()
                && a.plan_role_arns.is_none()
                && a.bootstrap_outputs_sha256.is_none()
                && a.modules.is_none()
                && a.versions.len() == 2
                && self
                    .grants()
                    .iter()
                    .all(|(name, _)| a.versions.contains_key(*name))
                && a.managed == 120
                && a.inventory_sha256 == INVENTORY
                && a.changes.is_empty()
                && a.inputs.len() == 4
                && a.inputs
                    .get("environment")
                    .is_some_and(|value| value == env)
                && a.inputs
                    .get("es_enabled")
                    .is_some_and(|value| value == "true")
                && a.inputs
                    .get("terraform_lock_file")
                    .is_some_and(|value| value == "require")
                && portals.is_some_and(
                    |pair| pair.default == default && pair.no_cancellation == no_cancellation
                ),
            "Stripe preview requires the exact route, catalog inputs, no-op inventory and DK/ES plan grants"
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_preview_rejects_full_live_keys_and_all_test_keys() {
        assert!(Mode::Live.accepts_key("rk_live_Fixture123"));
        for key in [
            "sk_live_Fixture123",
            "sk_test_Fixture123",
            "rk_test_Fixture123",
            "rk_live_",
            "rk_live_Fixture\n",
        ] {
            assert!(!Mode::Live.accepts_key(key));
        }
        assert!(Mode::Test.accepts_key("sk_test_Fixture123"));
        assert!(Mode::Test.accepts_key("rk_test_Fixture123"));
        assert!(!Mode::Test.accepts_key("rk_live_Fixture123"));
    }

    #[test]
    fn prod_preview_cannot_borrow_dev_inputs_or_request_a_write() {
        let mut approval = super::super::tests::approval();
        approval.organisation = "understory".into();
        approval.project_id = PROJECT_ID;
        approval.destination = "stripe-prod".into();
        approval.environment = approval.destination.clone();
        approval.state_id = format!("{}.{}", approval.destination, PROJECT_ID);
        approval.account_id.clear();
        approval.versions = Mode::Live
            .grants()
            .into_iter()
            .map(|(name, _)| (name.into(), 1))
            .collect();
        approval.inventory_sha256 = INVENTORY.into();
        approval.changes.clear();
        approval.managed = 120;
        let portals = r#"{"default":"bpc_1SEXcDK41TAB8L2XgU23VAy1","no_cancellation":"bpc_1SMb5nK41TAB8L2Xpr8QweCm"}"#;
        approval.inputs = [
            ("environment", "prod"),
            ("es_enabled", "true"),
            ("terraform_lock_file", "require"),
            ("dk_portal_configuration_ids", portals),
        ]
        .into_iter()
        .map(|(key, value)| (key.into(), value.into()))
        .collect();
        approval.check_policy().unwrap();
        let mut command = tokio::process::Command::new("tofu");
        approval.plan_inputs(&mut command);
        assert!(
            command
                .as_std()
                .get_envs()
                .all(|(name, _)| !name.to_string_lossy().contains("forest_role"))
        );

        let key = "dk_portal_configuration_ids";
        for unreviewed in [
            None,
            Some(
                r#"{"default":"bpc_1QA4aoK41TAB8L2XenBYH27y","no_cancellation":"bpc_1SMb8DK41TAB8L2XXI1SNfui"}"#,
            ),
        ] {
            approval.inputs.remove(key);
            if let Some(value) = unreviewed {
                approval.inputs.insert(key.into(), value.into());
            }
            assert!(approval.check_policy().is_err());
        }
        approval.inputs.insert(key.into(), portals.into());
        approval
            .changes
            .insert("stripe_price.live".into(), vec!["delete".into()]);
        assert!(approval.check_policy().is_err());
    }

    #[test]
    fn the_plan_grants_bind_mode_and_alias_without_an_aws_grant() {
        for (mode, own, other) in [(Mode::Test, "dev", "prod"), (Mode::Live, "prod", "dev")] {
            for (alias, variable) in [("dk", "stripe_api_key_dk"), ("es", "stripe_api_key_es")] {
                assert!(
                    matches!(mode.input(&format!("forest-stripe-{alias}-stripe-{own}-plan")), Some(Input::Stripe(v)) if v == variable)
                );
                assert!(
                    mode.input(&format!("forest-stripe-{alias}-stripe-{other}-plan"))
                        .is_none()
                );
                assert!(
                    mode.input(&format!("forest-stripe-{alias}-stripe-{own}-apply"))
                        .is_none()
                );
            }
            assert!(
                mode.input(&format!("forest-iac-stripe-{own}-plan"))
                    .is_none()
            );
        }
    }
}
