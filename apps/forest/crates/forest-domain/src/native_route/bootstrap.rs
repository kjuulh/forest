//! The two roots administering Forest's own accounts are comparison-only.
use std::collections::{BTreeMap, HashMap};

use serde::Serialize;
use sha2::{Digest, Sha256};
use uuid::Uuid;

pub mod proposal;

pub const ACCOUNTS: [&str; 14] = [
    "115578597962",
    "175686757891",
    "189949407637",
    "252552942159",
    "462774209206",
    "468540024576",
    "491799435350",
    "512494867227",
    "563068351425",
    "618060699933",
    "692859927079",
    "727646486141",
    "763173895271",
    "811822680778",
];

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Root {
    Aws,
    IamCore,
}

impl Root {
    pub fn named(name: &str) -> Option<Self> {
        match name {
            "aws" => Some(Self::Aws),
            "iam-core" => Some(Self::IamCore),
            _ => None,
        }
    }

    pub fn project(self) -> Uuid {
        match self {
            Self::Aws => Uuid::from_u128(0x126141eb_3cdf_4ce0_98b2_850a97c94311),
            Self::IamCore => Uuid::from_u128(0xe1b04dc8_4cb9_454c_8919_0e25824cfee8),
        }
    }

    pub fn permits_preview(self, target: Target<'_>) -> bool {
        target.organisation == "understory"
            && target.project == self.project()
            && Self::named(target.environment) == Some(self)
            && target.grants == 1
            && super::hex(target.outputs, 64)
            && self.permits_roles(target.roles)
            && self.permits_inputs(target.inputs)
    }

    pub fn permits_roles(self, roles: &BTreeMap<String, String>) -> bool {
        let role = match self {
            Self::Aws => "ForestNativeAwsPlan",
            Self::IamCore => "ForestNativeIamCorePlan",
        };
        roles.len() == ACCOUNTS.len()
            && ACCOUNTS.iter().all(|id| {
                roles
                    .get(*id)
                    .and_then(|arn| arn.strip_prefix("arn:aws:iam::"))
                    .and_then(|s| s.split_once(":role/"))
                    == Some((*id, role))
            })
    }

    pub fn permits_inputs(self, inputs: &HashMap<String, String>) -> bool {
        let get = |k: &str| inputs.get(k).map(String::as_str);
        if get("terraform_lock_file") != Some("require") || get("aws_region") != Some("eu-west-1") {
            return false;
        }
        match self {
            Self::Aws => inputs.len() == 2,
            Self::IamCore => {
                inputs.len() == 4
                    && get("management_account_id") == Some("468540024576")
                    && get("legacy_tfc_oidc_thumbprint").is_some_and(|s| super::hex(s, 40))
            }
        }
    }

    pub fn summary(self) -> &'static str {
        match self {
            Self::Aws => "",
            Self::IamCore => " Output updates: data_analyst_user, user_details.",
        }
    }

    pub fn accepts_outputs(self, outputs: &[Output<'_>], expected: &str) -> bool {
        let mut updates = 0;
        let mut previous = None;
        for row in outputs {
            if previous.is_some_and(|name| name >= row.name) || row.r#type.is_null() {
                return false;
            }
            previous = Some(row.name);
            let update =
                self == Self::IamCore && matches!(row.name, "data_analyst_user" | "user_details");
            updates += usize::from(update);
            if row.actions != [if update { "update" } else { "no-op" }] {
                return false;
            }
        }
        let correct_count = match self {
            Self::Aws => outputs.len() == 12,
            Self::IamCore => outputs.len() == 20 && updates == 2,
        };
        correct_count && output_digest(outputs) == expected
    }
}

pub struct Target<'a> {
    pub organisation: &'a str,
    pub project: Uuid,
    pub environment: &'a str,
    pub grants: usize,
    pub outputs: &'a str,
    pub roles: &'a BTreeMap<String, String>,
    pub inputs: &'a HashMap<String, String>,
}

pub fn protected_project(project: Uuid) -> bool {
    project == Root::Aws.project() || project == Root::IamCore.project()
}

pub fn recovered(
    version: i64,
    hash: &str,
    observed_version: Option<i64>,
    observed_hash: Option<&str>,
) -> bool {
    version > 0
        && super::hex(hash, 64)
        && observed_version == Some(version)
        && observed_hash == Some(hash)
}

/// Canonical JSON projection: sorted by name, fields in lexical order. No values.
#[derive(Serialize)]
pub struct Output<'a> {
    pub actions: &'a [String],
    pub name: &'a str,
    pub sensitive: bool,
    pub r#type: &'a serde_json::Value,
}

fn output_digest(outputs: &[Output<'_>]) -> String {
    let mut hash = Sha256::new();
    serde_json::to_writer(&mut hash, outputs).expect("JSON values to digest");
    format!("{:x}", hash.finalize())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_cross_root_or_phase_substitution() {
        let mut roles: BTreeMap<_, _> = ACCOUNTS
            .iter()
            .map(|id| {
                (
                    id.to_string(),
                    format!("arn:aws:iam::{id}:role/ForestNativeAwsPlan"),
                )
            })
            .collect();
        assert!(Root::Aws.permits_roles(&roles));
        assert!(!Root::IamCore.permits_roles(&roles));
        roles.insert(
            ACCOUNTS[0].into(),
            format!("arn:aws:iam::{}:role/ForestNativeAwsApply", ACCOUNTS[0]),
        );
        assert!(!Root::Aws.permits_roles(&roles));
        roles.remove(ACCOUNTS[0]);
        assert!(!Root::Aws.permits_roles(&roles));
    }

    #[test]
    fn a_recovery_drill_on_a_different_head_does_not_count() {
        let hash = "a".repeat(64);
        assert!(recovered(3, &hash, Some(3), Some(&hash)));
        assert!(!recovered(3, &hash, Some(2), Some(&hash)));
        assert!(!recovered(3, &hash, Some(3), Some(&"b".repeat(64))));
    }

    #[test]
    fn output_types_sensitivity_and_the_complete_unchanged_set_are_committed() {
        let names = (0..12).map(|i| format!("name{i:02}")).collect::<Vec<_>>();
        let kind = serde_json::json!("string");
        let actions = ["no-op".to_string()];
        let mut rows = names
            .iter()
            .map(|name| Output {
                actions: &actions,
                name,
                sensitive: false,
                r#type: &kind,
            })
            .collect::<Vec<_>>();
        let hash = output_digest(&rows);
        assert!(Root::Aws.accepts_outputs(&rows, &hash));
        assert!(!Root::Aws.accepts_outputs(&rows[1..], &hash));
        rows[1].sensitive = true;
        assert!(!Root::Aws.accepts_outputs(&rows, &hash));
        rows[1].sensitive = false;
        let other = serde_json::json!("number");
        rows[1].r#type = &other;
        assert!(!Root::Aws.accepts_outputs(&rows, &hash));
    }
}
