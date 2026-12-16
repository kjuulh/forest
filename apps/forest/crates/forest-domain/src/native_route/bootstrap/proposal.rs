//! Bootstrap proposals use operator-pinned documents, but each root's permitted
//! change and phase roles are fixed here, not by the catalog, source or plan.
use std::{
    collections::{BTreeMap, HashSet},
    fmt,
    marker::PhantomData,
};

use serde::{Deserialize, Deserializer, Serialize, de};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::{ACCOUNTS, Root};
use crate::native_route::{Refused, hex};

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Proposal {
    pub state_version: i64,
    pub state_sha256: String,
    pub parity_sha256: String,
    pub parity_clearance: String,
    pub parity_approval: String,
    pub plan_version: i64,
    pub apply_version: i64,
    pub expires_at: String,
    #[serde(deserialize_with = "unique_map")]
    pub plan_role_arns: BTreeMap<String, String>,
    #[serde(deserialize_with = "unique_map")]
    pub apply_role_arns: BTreeMap<String, String>,
    #[serde(deserialize_with = "unique_map")]
    pub inputs: BTreeMap<String, String>,
    pub targets: Vec<String>,
    #[serde(deserialize_with = "unique_map")]
    pub inline_policy_contracts: BTreeMap<String, InlinePolicyContract>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InlinePolicyContract {
    pub name: String,
    pub role: String,
    pub policy_sha256: String,
}

// serde's default map deserializer silently keeps the last value. Reject
// ambiguity both in the operator contract and inside JSON policy strings.
fn unique_map<'de, D, T>(d: D) -> Result<BTreeMap<String, T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    struct Unique<T>(PhantomData<T>);
    impl<'de, T: Deserialize<'de>> de::Visitor<'de> for Unique<T> {
        type Value = BTreeMap<String, T>;

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("an object with unique keys")
        }

        fn visit_map<M: de::MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
            let mut rows = BTreeMap::new();
            while let Some((key, value)) = map.next_entry()? {
                if rows.insert(key, value).is_some() {
                    return Err(de::Error::custom("duplicate object key"));
                }
            }
            Ok(rows)
        }
    }
    d.deserialize_map(Unique(PhantomData))
}

const READERS: [(&str, &str); 7] = [
    ("core_dev", "ForestNativeCoreDevPlan"),
    ("core_prod", "ForestNativeCoreProdPlan"),
    ("data_dev", "ForestNativeDataDevPlan"),
    ("data_prod", "ForestNativeDataProdPlan"),
    ("finance", "ForestNativeFinancePlan"),
    ("platform_dev", "ForestNativePlatformDevPlan"),
    ("platform_prod", "ForestNativePlatformProdPlan"),
];
const DEPENDENCIES: [&str; 6] = [
    "module.github_oidc_dev.data.tls_certificate.this",
    "module.github_oidc_prod.data.tls_certificate.this",
    "module.github_oidc_integrations_dev.data.tls_certificate.this",
    "module.github_oidc_integrations_prod.data.tls_certificate.this",
    "module.github_oidc_platform_dev.data.tls_certificate.this",
    "module.github_oidc_platform_prod.data.tls_certificate.this",
];
const INLINE: &str = "aws_iam_role_policy.plan_secret_values[0]";
const ATTACHMENT: &str = "aws_iam_role_policy_attachment.inventory";
const POLICY_NAME: &str = "ForestNativePlanSecretValues";
const OLD_POLICY: &str = "arn:aws:iam::aws:policy/job-function/ViewOnlyAccess";
const NEW_POLICY: &str = "arn:aws:iam::aws:policy/ReadOnlyAccess";

fn target(address: &str) -> Option<(&str, &'static str)> {
    let (module, resource) = address
        .strip_prefix("module.forest_native_")?
        .split_once('.')?;
    if !matches!(resource, INLINE | ATTACHMENT) {
        return None;
    }
    let &(_, role) = READERS.iter().find(|(name, _)| *name == module)?;
    Some((resource, role))
}

const AWS_BACKUP: &str = "aws_backup_global_settings.cross_account";

fn writer(root: Root, account: &str) -> &'static str {
    match (root, account) {
        (Root::Aws, "468540024576") => "TrustedEntity_ForestNativeAws",
        (Root::Aws, "763173895271") => "ForestNativeAwsApply",
        (Root::IamCore, "763173895271") => "ForestNativeIamCoreApply",
        (_, "115578597962" | "189949407637" | "692859927079") => "TrustedEntity_HoldbarIAM",
        _ => "TrustedEntity_UnderstoryIAM",
    }
}

pub(in crate::native_route) fn manual_approval(mode: &str, plan: &Value) -> Result<(), Refused> {
    match mode {
        "plan" if plan["approval_status"].is_null() => Ok(()),
        "deploy"
            if plan["approved_by"]
                .as_str()
                .is_some_and(|s| !s.trim().is_empty())
                && plan["approval_at"].is_string() =>
        {
            Ok(())
        }
        _ => Err(Refused("proposal requires a separate manual approval")),
    }
}

impl Proposal {
    /// Validate the operator binding without reading a clock. The executor
    /// must also enforce the deadline and compare the pinned state head.
    fn validate(&self, root: Root) -> Result<(), Refused> {
        self.check_receipts()?;
        self.check_measured_head()?;
        self.check_bindings(root)?;
        match root {
            Root::IamCore => self.check_targets(),
            Root::Aws
                if self.targets == [AWS_BACKUP] && self.inline_policy_contracts.is_empty() =>
            {
                Ok(())
            }
            Root::Aws => Err(Refused("incorrect AWS Backup proposal target")),
        }
    }

    pub(in crate::native_route) fn check_route(
        &self,
        route: &crate::native_route::Route,
        intake: bool,
    ) -> Result<(), Refused> {
        let root = Root::named(&route.destination)
            .filter(|root| !intake && route.project_id == root.project())
            .ok_or(Refused("expected an independent bootstrap proposal"))?;
        self.validate(root)
    }

    fn check_receipts(&self) -> Result<(), Refused> {
        if self.state_version <= 0
            || !hex(&self.state_sha256, 64)
            || !hex(&self.parity_sha256, 64)
            || self.plan_version <= 0
            || self.apply_version <= 0
            || !matches!(self.expires_at.as_bytes().get(10), Some(b'T' | b't'))
            || !(self.expires_at.ends_with(['Z', 'z']) || self.expires_at.ends_with("+00:00"))
            || chrono::DateTime::parse_from_rfc3339(&self.expires_at).is_err()
        {
            return Err(Refused(
                "invalid proposal versions, state or parity digest, or UTC expiry",
            ));
        }
        Ok(())
    }

    // The intake stage persisted the digest of the *clearance*, which in
    // turn pins the exact approval JSON containing the measured version.
    // Reconstruct that chain instead of trusting a second operator assertion.
    fn check_measured_head(&self) -> Result<(), Refused> {
        #[derive(Deserialize)]
        struct Clearance {
            approval_sha256: String,
        }
        #[derive(Deserialize)]
        struct Head {
            state_version: i64,
            state_sha256: String,
        }
        let clearance: Clearance = serde_json::from_str(&self.parity_clearance)
            .map_err(|_| Refused("invalid prior clearance"))?;
        let head: Head = serde_json::from_str(&self.parity_approval)
            .map_err(|_| Refused("invalid prior approval"))?;
        if format!("{:x}", Sha256::digest(&self.parity_clearance)) != self.parity_sha256
            || format!("{:x}", Sha256::digest(&self.parity_approval)) != clearance.approval_sha256
            || head.state_version != self.state_version
            || head.state_sha256 != self.state_sha256
        {
            return Err(Refused(
                "proposal must use the exact head measured by parity",
            ));
        }
        Ok(())
    }

    fn check_bindings(&self, root: Root) -> Result<(), Refused> {
        if !root.permits_roles(&self.plan_role_arns)
            || self.apply_role_arns.len() != ACCOUNTS.len()
            || !ACCOUNTS.iter().all(|&id| {
                self.apply_role_arns
                    .get(id)
                    .and_then(|arn| arn.strip_prefix("arn:aws:iam::"))
                    .and_then(|s| s.split_once(":role/"))
                    == Some((id, writer(root, id)))
            })
        {
            return Err(Refused("incorrect bootstrap phase roles"));
        }
        let input = |key: &str| self.inputs.get(key).map(String::as_str);
        let exact = match root {
            Root::Aws => self.inputs.len() == 2,
            Root::IamCore => {
                self.inputs.len() == 4
                    && input("management_account_id") == Some("468540024576")
                    && input("legacy_tfc_oidc_thumbprint").is_some_and(|s| hex(s, 40))
            }
        };
        if !exact
            || input("terraform_lock_file") != Some("require")
            || input("aws_region") != Some("eu-west-1")
        {
            return Err(Refused("incorrect bootstrap proposal inputs"));
        }
        Ok(())
    }

    fn check_targets(&self) -> Result<(), Refused> {
        if self.targets.len() != 2 * READERS.len() + DEPENDENCIES.len()
            || self.targets.iter().enumerate().any(|(i, address)| {
                self.targets[..i].contains(address)
                    || (target(address).is_none() && !DEPENDENCIES.contains(&address.as_str()))
            })
        {
            return Err(Refused("incorrect IAM Core proposal targets"));
        }
        if self.inline_policy_contracts.len() != READERS.len()
            || !self
                .inline_policy_contracts
                .iter()
                .all(|(address, policy)| {
                    matches!(target(address), Some((INLINE, role)) if role == policy.role)
                        && policy.name == POLICY_NAME
                        && hex(&policy.policy_sha256, 64)
                })
        {
            return Err(Refused("incorrect IAM Core inline policy contracts"));
        }
        Ok(())
    }

    /// Check the JSON rendering of the saved plan, both before approval and
    /// before application. Never put plan values into a refusal.
    pub fn check_plan(&self, root: Root, plan: &Value) -> Result<(), Refused> {
        self.validate(root)?;
        if !successful(plan) {
            return Err(Refused("unsupported, failed or incomplete bootstrap plan"));
        }
        let drift = plan.get("resource_drift");
        let expected_drift = match root {
            Root::Aws => drift.is_none_or(|v| v.as_array().is_some_and(Vec::is_empty)),
            Root::IamCore => permits_refresh(drift),
        };
        if !expected_drift {
            return Err(Refused("unexpected bootstrap refresh drift"));
        }
        if !checks_pass(root, &plan["checks"]) {
            return Err(Refused("unexpected bootstrap check results"));
        }
        if let Some(outputs) = plan.get("output_changes")
            && !outputs
                .as_object()
                .is_some_and(|m| m.values().all(unchanged))
        {
            return Err(Refused("unexpected bootstrap output change"));
        }
        let rows = plan["resource_changes"]
            .as_array()
            .ok_or(Refused("missing bootstrap resource changes"))?;
        let mut seen = HashSet::with_capacity(rows.len());
        let mut changed = 0;
        for row in rows {
            let address = row["address"]
                .as_str()
                .filter(|s| !s.trim().is_empty())
                .ok_or(Refused("missing bootstrap resource address"))?;
            let change = &row["change"];
            if !seen.insert(address) || !stable_address(row) {
                return Err(Refused("ambiguous, moved, deposed or imported resource"));
            }
            if unchanged(change) {
                continue;
            }
            let permitted = match root {
                Root::IamCore => self.permits_change(address, row),
                Root::Aws => aws_backup_update(address, row),
            };
            if row["mode"] != "managed" || !permitted {
                return Err(Refused("unexpected bootstrap resource change"));
            }
            changed += 1;
        }
        // Every change has a unique address in the root's exact set.
        let expected = match root {
            Root::Aws => 1,
            Root::IamCore => 2 * READERS.len(),
        };
        if changed != expected {
            return Err(Refused("incomplete bootstrap change set"));
        }
        Ok(())
    }

    fn permits_change(&self, address: &str, row: &Value) -> bool {
        let Some((resource, role)) = target(address) else {
            return false;
        };
        let change = &row["change"];
        let before = &change["before"];
        let after = &change["after"];
        if !resource_identity(row, address, resource)
            || after["role"] != role
            || !known_policy(change, resource)
        {
            return false;
        }
        match resource {
            INLINE => self.inline_policy_contracts[address].matches(change),
            ATTACHMENT => {
                actions(change, &["create", "delete"])
                    && before["role"] == role
                    && before["policy_arn"] == OLD_POLICY
                    && after["policy_arn"] == NEW_POLICY
            }
            _ => false,
        }
    }
}

fn aws_backup_update(address: &str, row: &Value) -> bool {
    let change = &row["change"];
    let (Some(before), Some(after)) = (change["before"].as_object(), change["after"].as_object())
    else {
        return false;
    };
    address == AWS_BACKUP
        && row["type"] == "aws_backup_global_settings"
        && row["name"] == "cross_account"
        && row.get("index").is_none()
        && row.get("module_address").is_none()
        && aws_provider(&row["provider_name"])
        && actions(change, &["update"])
        && change["after_unknown"]
            .as_object()
            .is_some_and(|_| known(&change["after_unknown"]))
        && change
            .get("replace_paths")
            .is_none_or(|v| v.as_array().is_some_and(Vec::is_empty))
        && before.get("id").and_then(Value::as_str) == Some("468540024576")
        && before.len() == after.len()
        && before
            .iter()
            .all(|(key, value)| key == "global_settings" || after.get(key) == Some(value))
        && before.get("global_settings")
            == Some(&json!({
                "isCrossAccountBackupEnabled": "true",
                "isDelegatedAdministratorEnabled": "false",
                "isMpaEnabled": "false",
            }))
        && after.get("global_settings") == Some(&json!({"isCrossAccountBackupEnabled": "true"}))
}

impl InlinePolicyContract {
    fn matches(&self, change: &Value) -> bool {
        let after = &change["after"];
        actions(change, &["create"])
            && change.get("before") == Some(&Value::Null)
            && after["name"] == self.name
            && after["name_prefix"].is_null()
            && after["policy"]
                .as_str()
                .is_some_and(|text| matches_policy(text, &self.policy_sha256))
    }
}

fn stable_address(row: &Value) -> bool {
    matches!(row["mode"].as_str(), Some("managed" | "data"))
        && row.get("previous_address").is_none()
        && row.get("deposed").is_none()
        && row["change"].get("importing").is_none()
        && row["change"].get("generated_config").is_none()
}

fn resource_identity(row: &Value, address: &str, resource: &str) -> bool {
    let (kind, name) = match resource {
        INLINE => ("aws_iam_role_policy", "plan_secret_values"),
        ATTACHMENT => ("aws_iam_role_policy_attachment", "inventory"),
        _ => return false,
    };
    row.get("type").is_none_or(|v| v == kind)
        && row.get("name").is_none_or(|v| v == name)
        && row
            .get("index")
            .is_none_or(|v| resource == INLINE && v == 0)
        && row.get("module_address").is_none_or(|v| {
            address
                .strip_suffix(resource)
                .and_then(|s| s.strip_suffix('.'))
                == v.as_str()
        })
        && row.get("provider_name").is_none_or(aws_provider)
}

fn aws_provider(value: &Value) -> bool {
    matches!(
        value.as_str(),
        Some("registry.terraform.io/hashicorp/aws" | "registry.opentofu.org/hashicorp/aws")
    )
}

// Only the generated ID and unused name prefix can remain unknown.
fn known_policy(change: &Value, resource: &str) -> bool {
    change["after_unknown"].as_object().is_some_and(|markers| {
        markers.iter().all(|(key, value)| {
            value == false
                || (value == true && (key == "id" || (resource == INLINE && key == "name_prefix")))
        })
    })
}

// Like the comparison reader, admit only the pinned OpenTofu report schema.
// This version emits `errored` but does not normally emit `complete`.
fn successful(plan: &Value) -> bool {
    plan["format_version"] == "1.2"
        && plan["terraform_version"] == "1.13.11"
        && plan["errored"] == false
        && plan["configuration"].is_object()
        && plan["planned_values"].is_object()
        && plan["timestamp"].is_string()
        && plan.get("complete").is_none_or(|v| v == true)
        && plan.get("applyable").is_none_or(|v| v == true)
        && plan
            .get("deferred_changes")
            .is_none_or(|rows| rows.as_array().is_some_and(Vec::is_empty))
        && plan.as_object().is_some_and(|fields| {
            fields.keys().all(|key| {
                matches!(
                    key.as_str(),
                    "format_version"
                        | "terraform_version"
                        | "errored"
                        | "configuration"
                        | "planned_values"
                        | "timestamp"
                        | "variables"
                        | "prior_state"
                        | "relevant_attributes"
                        | "resource_changes"
                        | "output_changes"
                        | "resource_drift"
                        | "checks"
                        | "complete"
                        | "applyable"
                        | "deferred_changes"
                )
            })
        })
}

// Refresh reports the already-attached policies on each imported role, not
// requests to update the roles. Only accept those exact seven mirrors.
fn permits_refresh(drift: Option<&Value>) -> bool {
    let Some(rows) = drift else { return true };
    let Some(rows) = rows.as_array() else {
        return false;
    };
    if rows.is_empty() {
        return true;
    }
    let mut seen = HashSet::new();
    rows.len() == READERS.len()
        && rows.iter().all(|row| {
            let Some(address) = row["address"].as_str() else {
                return false;
            };
            let Some(module) = address
                .strip_prefix("module.forest_native_")
                .and_then(|s| s.strip_suffix(".aws_iam_role.plan"))
            else {
                return false;
            };
            let Some(&(_, role)) = READERS.iter().find(|(name, _)| *name == module) else {
                return false;
            };
            seen.insert(module)
                && row["mode"] == "managed"
                && row.get("previous_address").is_none()
                && row.get("deposed").is_none()
                && role_mirror(&row["change"], role)
        })
}

fn role_mirror(change: &Value, role: &str) -> bool {
    // SHA-256 of compact, recursively key-sorted NoRoleChaining JSON.
    const NO_CHAINING: &str = "03cc48df0cf927ad2b82248d391cd73a683a42286168142b135b1518922cc5bf";
    let (Some(before), Some(after)) = (change["before"].as_object(), change["after"].as_object())
    else {
        return false;
    };
    let Some([inline]) = after
        .get("inline_policy")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
    else {
        return false;
    };
    actions(change, &["update"])
        && change.get("importing").is_none()
        && only_mirror_fields(before, after)
        && after.get("name").and_then(Value::as_str) == Some(role)
        && after
            .get("managed_policy_arns")
            .and_then(Value::as_array)
            .is_some_and(|p| p.as_slice() == [OLD_POLICY])
        && inline["name"] == "NoRoleChaining"
        && inline["policy"]
            .as_str()
            .is_some_and(|text| matches_policy(text, NO_CHAINING))
}

fn only_mirror_fields(
    before: &serde_json::Map<String, Value>,
    after: &serde_json::Map<String, Value>,
) -> bool {
    before.len() == after.len()
        && ["tags", "inline_policy", "managed_policy_arns"]
            .iter()
            .all(|&key| before.contains_key(key))
        && before.iter().all(|(k, v)| match k.as_str() {
            "tags" => {
                v.is_null()
                    && after
                        .get(k)
                        .and_then(Value::as_object)
                        .is_some_and(|m| m.is_empty())
            }
            "inline_policy" | "managed_policy_arns" => v.as_array().is_some_and(Vec::is_empty),
            _ => after.get(k) == Some(v),
        })
}

fn checks_pass(root: Root, checks: &Value) -> bool {
    let Some(rows) = checks.as_array() else {
        return false;
    };
    let mut unknown = Vec::new();
    let mut passed = HashSet::new();
    for row in rows {
        match check_result(row) {
            Some((kind, name, 0)) => unknown.push((kind, name)),
            Some(check) if passed.insert(check) => {}
            _ => return false,
        }
    }
    // The pinned provider inputs are evaluated even in a targeted plan.
    if !passed.remove(&("var", "var.forest_role_arns", 1)) {
        return false;
    }
    unknown.sort_unstable();
    match root {
        Root::Aws => {
            passed.is_empty()
                && unknown
                    == [
                        (
                            "resource",
                            "aws_cloudwatch_log_metric_filter.giftcard_writes",
                        ),
                        ("resource", "aws_config_configuration_aggregator.org"),
                    ]
        }
        Root::IamCore => {
            passed.remove(&("var", "var.management_account_id", 1))
                && passed.len() == READERS.len()
                && READERS.iter().all(|(module, _)| {
                    let name = format!("module.forest_native_{module}.aws_iam_user.source");
                    passed.contains(&("resource", name.as_str(), 2))
                })
                && iam_unselected_checks(&unknown)
        }
    }
}

fn iam_unselected_checks(checks: &[(&str, &str)]) -> bool {
    // Exact sorted "kind:to_display\n" inventory for #236, excluding the
    // two root variables evaluated by the hosted provider configuration.
    const UNSELECTED: &str = "f807e27ed2b0a90712ab7fc68f2c4ac7a4bf218b0c938bfa438f1dd1fc98da0c";
    let mut hash = Sha256::new();
    for (kind, name) in checks {
        hash.update(kind);
        hash.update(b":");
        hash.update(name);
        hash.update(b"\n");
    }
    format!("{:x}", hash.finalize()) == UNSELECTED
}

fn check_result(row: &Value) -> Option<(&str, &str, usize)> {
    let name = row["address"]["to_display"].as_str()?;
    let kind = row["address"]["kind"].as_str()?;
    if !matches!(kind, "resource" | "var") || name.contains('\n') {
        return None;
    }
    match row["status"].as_str()? {
        "unknown"
            if row
                .get("instances")
                .is_none_or(|v| v.as_array().is_some_and(Vec::is_empty)) =>
        {
            Some((kind, name, 0))
        }
        "pass" => {
            let instances = row["instances"].as_array()?;
            (!instances.is_empty() && instances.iter().all(|c| c["status"] == "pass")).then_some((
                kind,
                name,
                instances.len(),
            ))
        }
        _ => None,
    }
}

fn actions(change: &Value, expected: &[&str]) -> bool {
    change["actions"]
        .as_array()
        .is_some_and(|a| a.as_slice() == expected)
}

fn unchanged(change: &Value) -> bool {
    actions(change, &["no-op"])
        && change.get("importing").is_none()
        && change.get("before") == change.get("after")
        && change.get("after_unknown").is_none_or(known)
}

fn known(marker: &Value) -> bool {
    match marker {
        Value::Bool(false) => true,
        Value::Array(values) => values.iter().all(known),
        Value::Object(object) => object.values().all(known),
        _ => false,
    }
}

// Canonical policy encoding: compact UTF-8, recursive lexical object order,
// arrays in plan order, no trailing newline. Do not rely on serde_json's
// preserve_order feature being disabled elsewhere in the workspace.
#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum Document {
    Object(#[serde(deserialize_with = "unique_map")] BTreeMap<String, Document>),
    Array(Vec<Document>),
    Text(String),
    Number(serde_json::Number),
    Bool(bool),
    Null,
}

fn matches_policy(text: &str, expected: &str) -> bool {
    let Ok(Document::Object(policy)) = serde_json::from_str(text) else {
        return false;
    };
    let mut hash = Sha256::new();
    serde_json::to_writer(&mut hash, &policy).is_ok()
        && format!("{:x}", hash.finalize()) == expected
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const EXAMPLE: &str = r#"{ "z":1, "a":[{"b":2, "a":1}, 3] }"#;
    const CANONICAL: &[u8] = br#"{"a":[{"a":1,"b":2},3],"z":1}"#;

    fn phase_roles(role: impl Fn(&str) -> &'static str) -> BTreeMap<String, String> {
        ACCOUNTS
            .iter()
            .map(|&id| {
                (
                    id.to_owned(),
                    format!("arn:aws:iam::{id}:role/{}", role(id)),
                )
            })
            .collect()
    }

    fn proposal() -> Proposal {
        let mut contracts = BTreeMap::new();
        let mut targets = Vec::new();
        for (module, role) in READERS {
            let address = format!("module.forest_native_{module}.{INLINE}");
            targets.push(format!("module.forest_native_{module}.{ATTACHMENT}"));
            targets.push(address.clone());
            contracts.insert(
                address,
                InlinePolicyContract {
                    name: POLICY_NAME.into(),
                    role: role.into(),
                    policy_sha256: format!("{:x}", Sha256::digest(CANONICAL)),
                },
            );
        }
        targets.extend(DEPENDENCIES.map(String::from));
        let parity_approval = json!({"state_version":70,"state_sha256":"f".repeat(64)}).to_string();
        let parity_clearance =
            json!({"approval_sha256":format!("{:x}",Sha256::digest(&parity_approval))}).to_string();
        Proposal {
            state_version: 70,
            state_sha256: "f".repeat(64),
            parity_sha256: format!("{:x}", Sha256::digest(&parity_clearance)),
            parity_clearance,
            parity_approval,
            plan_version: 1,
            apply_version: 1,
            expires_at: "2027-01-01T10:00:00Z".into(),
            plan_role_arns: phase_roles(|_| "ForestNativeIamCorePlan"),
            apply_role_arns: phase_roles(|id| writer(Root::IamCore, id)),
            inputs: BTreeMap::from([
                ("terraform_lock_file".into(), "require".into()),
                ("management_account_id".into(), "468540024576".into()),
                ("aws_region".into(), "eu-west-1".into()),
                ("legacy_tfc_oidc_thumbprint".into(), "d".repeat(40)),
            ]),
            targets,
            inline_policy_contracts: contracts,
        }
    }

    #[test]
    fn a_proposal_requires_its_own_receipt_and_a_human_approval_before_deploy() {
        use crate::native_route::Route;
        use uuid::Uuid;
        let mut spec = json!({
            "project_id":Root::IamCore.project(), "project":"infrastructure-iam-core", "organisation":"understory",
            "git_ref":"refs/heads/main", "repository":"https://github.com/understory-io/infrastructure-iam-core",
            "environment_id":Uuid::now_v7(), "environment":"iam-core", "destination":"iam-core",
            "destination_id":Uuid::now_v7(), "pipeline_id":Uuid::now_v7(),
            "approved":{"artifact_id":Uuid::now_v7(),"files":{"main.tf":"a".repeat(64),".terraform.lock.hcl":"b".repeat(64),"forest/config.json":"c".repeat(64)},
                "commit":"c".repeat(40),"proposal":proposal()}
        });
        let route: Route = serde_json::from_value(spec.clone()).unwrap();
        route.validate().unwrap();
        spec["approved"]["intake_sha256"] = json!("d".repeat(64));
        assert!(
            serde_json::from_value::<Route>(spec)
                .unwrap()
                .validate()
                .is_err()
        );
        let release = Uuid::now_v7();
        let mut states = json!({"plan-iam-core":{"approval_status":"APPROVED","status":"SUCCEEDED"},
                                "deploy-iam-core":{"status":"ACTIVE","release_ids":[release]}});
        let can_deploy =
            |s: &Value| route.check_dispatch("deploy", Some("deploy-iam-core"), s, release);
        assert!(can_deploy(&states).is_err());
        states["plan-iam-core"]["approved_by"] = json!("operator");
        states["plan-iam-core"]["approval_at"] = json!("2026-12-15T12:00:00Z");
        can_deploy(&states).unwrap();
        states["plan-iam-core"]["approval_status"] = json!("AWAITING_APPROVAL");
        assert!(can_deploy(&states).is_err());
    }

    fn report() -> Value {
        let mut rows = Vec::new();
        for (module, role) in READERS {
            rows.push(json!({
                "mode":"managed", "address":format!("module.forest_native_{module}.{INLINE}"),
                "change":{"actions":["create"], "before":null, "after_unknown":{"id":true},
                    "after":{"role":role, "name":POLICY_NAME, "policy":EXAMPLE}}
            }));
            rows.push(json!({
                "mode":"managed", "address":format!("module.forest_native_{module}.{ATTACHMENT}"),
                "change":{"actions":["create", "delete"], "after_unknown":{"id":true},
                    "before":{"role":role, "policy_arn":OLD_POLICY},
                    "after":{"role":role, "policy_arn":NEW_POLICY}}
            }));
        }
        rows.push(
            json!({"address":DEPENDENCIES[0], "mode":"data", "change":{"actions":["no-op"]}}),
        );
        let mut checks: Vec<_> = include_str!("fixtures/iam-core-236-unselected-checks.txt")
            .lines()
            .map(|line| {
                let (kind, name) = line.split_once(':').unwrap();
                json!({"address":{"kind":kind,"to_display":name},"status":"unknown"})
            })
            .collect();
        checks.push(passed_check("var", "var.forest_role_arns", 1));
        checks.push(passed_check("var", "var.management_account_id", 1));
        for (module, _) in READERS {
            checks.push(passed_check(
                "resource",
                &format!("module.forest_native_{module}.aws_iam_user.source"),
                2,
            ));
        }
        json!({
            "format_version":"1.2", "terraform_version":"1.13.11", "errored":false,
            "timestamp":"2026-12-15T00:00:00Z", "configuration":{}, "planned_values":{},
            "resource_changes":rows, "output_changes":{"stable":{"actions":["no-op"]}},
            "checks":checks
        })
    }

    fn passed_check(kind: &str, name: &str, instances: usize) -> Value {
        json!({
            "address":{"kind":kind,"to_display":name},
            "status":"pass",
            "instances":vec![json!({"status":"pass"}); instances]
        })
    }

    #[test]
    fn accepts_the_full_reader_swap_with_canonical_policies_and_unchanged_dependencies() {
        let bytes = serde_json::to_vec(&proposal()).unwrap();
        let approved: Proposal = serde_json::from_slice(&bytes).unwrap();
        approved.check_plan(Root::IamCore, &report()).unwrap();
    }

    #[test]
    fn duplicate_catalog_maps_and_extra_fields_are_not_last_writer_wins() {
        let raw = serde_json::to_string(&proposal()).unwrap();
        for (needle, replacement) in [
            ("\"inputs\":{", "\"inputs\":{\"aws_region\":\"other\","),
            (
                "\"plan_role_arns\":{",
                "\"plan_role_arns\":{\"115578597962\":\"other\",",
            ),
            ("\"state_version\":", "\"unknown\":true,\"state_version\":"),
            ("\"policy_sha256\":", "\"policy\":{},\"policy_sha256\":"),
        ] {
            assert!(
                serde_json::from_str::<Proposal>(&raw.replacen(needle, replacement, 1)).is_err()
            );
        }
    }

    #[test]
    fn state_and_parity_receipts_and_expiry_are_required_and_unambiguous() {
        for (field, invalid) in [
            ("state_version", json!(0)),
            ("state_version", json!(71)),
            ("state_sha256", json!("a".repeat(64))),
            (
                "parity_approval",
                json!(json!({"state_version":71,"state_sha256":"f".repeat(64)}).to_string()),
            ),
            ("parity_clearance", json!("{}")),
            ("plan_version", json!(-1)),
            ("apply_version", json!(0)),
            ("state_sha256", json!("a".repeat(63))),
            ("parity_sha256", json!("A".repeat(64))),
            ("expires_at", json!("2027-01-01T10:00:00+01:00")),
            ("expires_at", json!("2027-02-29T10:00:00Z")),
        ] {
            let mut catalog = serde_json::to_value(proposal()).unwrap();
            catalog[field] = invalid;
            let p = serde_json::from_value::<Proposal>(catalog).unwrap();
            assert!(p.validate(Root::IamCore).is_err());
        }
    }

    #[test]
    fn operator_inputs_cannot_rebind_the_phases_or_widen_the_target_set() {
        let mut p = proposal();
        p.apply_role_arns
            .insert(ACCOUNTS[0].into(), p.plan_role_arns[ACCOUNTS[0]].clone());
        assert!(p.validate(Root::IamCore).is_err());
        let mut p = proposal();
        p.apply_role_arns
            .insert(ACCOUNTS[0].into(), p.apply_role_arns[ACCOUNTS[1]].clone());
        assert!(p.validate(Root::IamCore).is_err());
        let mut p = proposal();
        p.inputs.insert("forest_role_arns".into(), "{}".into());
        assert!(p.validate(Root::IamCore).is_err());
        let mut p = proposal();
        p.targets[0] = p.targets[1].clone();
        assert!(p.validate(Root::IamCore).is_err());
        let mut p = proposal();
        p.targets[0] = "module.forest_native_finance".into();
        assert!(p.validate(Root::IamCore).is_err());
        let mut p = proposal();
        p.inline_policy_contracts.values_mut().next().unwrap().role =
            "ForestNativeFinancePlan".into();
        assert!(p.validate(Root::IamCore).is_err());
    }

    #[test]
    fn policy_contents_array_order_and_unknown_markers_are_bound_without_echoing_values() {
        let p = proposal();
        let mut other = proposal();
        let contract = other.inline_policy_contracts.values_mut().next().unwrap();
        contract.policy_sha256 = "c".repeat(64);
        assert!(other.check_plan(Root::IamCore, &report()).is_err());
        for policy in [
            "not-json",
            r#"{"a":[{"a":1,"b":2},3],"z":"private-value"}"#,
            r#"{"a":[3,{"a":1,"b":2}],"z":1}"#,
            r#"{"a":[{"a":9,"a":1,"b":2},3],"z":1}"#,
        ] {
            let mut plan = report();
            plan["resource_changes"][0]["change"]["after"]["policy"] = json!(policy);
            let err = p.check_plan(Root::IamCore, &plan).unwrap_err();
            assert!(!err.to_string().contains("private-value"));
        }
        for (index, key) in [(0, "policy"), (0, "name"), (1, "role"), (1, "policy_arn")] {
            let mut plan = report();
            plan["resource_changes"][index]["change"]["after_unknown"][key] = json!(true);
            assert!(p.check_plan(Root::IamCore, &plan).is_err());
        }
    }

    #[test]
    fn refuses_wrong_roles_reversed_replacements_imports_and_duplicate_or_missing_changes() {
        let p = proposal();
        for (path, value) in [
            ("/0/change/after/role", json!("ForestNativeCoreProdPlan")),
            ("/1/change/before/role", json!("ForestNativeCoreProdPlan")),
            ("/1/change/after/policy_arn", json!(OLD_POLICY)),
            ("/1/change/before/policy_arn", json!(NEW_POLICY)),
            ("/1/change/actions", json!(["delete", "create"])),
            ("/14/change/actions", json!(["read"])),
        ] {
            let mut plan = report();
            *plan["resource_changes"].pointer_mut(path).unwrap() = value;
            assert!(p.check_plan(Root::IamCore, &plan).is_err());
        }
        let mut plan = report();
        plan["resource_changes"][14]["change"]["importing"] = json!({"id":"other"});
        assert!(p.check_plan(Root::IamCore, &plan).is_err());
        let mut plan = report();
        plan["resource_changes"][0]["previous_address"] = json!("other");
        assert!(p.check_plan(Root::IamCore, &plan).is_err());
        let mut plan = report();
        plan["resource_changes"][0] = plan["resource_changes"][2].clone();
        assert!(p.check_plan(Root::IamCore, &plan).is_err());
        plan["resource_changes"].as_array_mut().unwrap().remove(0);
        assert!(p.check_plan(Root::IamCore, &plan).is_err());
    }

    fn aws_proposal() -> Proposal {
        let mut p = proposal();
        p.plan_role_arns = phase_roles(|_| "ForestNativeAwsPlan");
        p.apply_role_arns = phase_roles(|id| writer(Root::Aws, id));
        p.inputs.remove("management_account_id");
        p.inputs.remove("legacy_tfc_oidc_thumbprint");
        p.targets = vec![AWS_BACKUP.into()];
        p.inline_policy_contracts.clear();
        p
    }

    fn aws_report() -> Value {
        let mut report = report();
        report["checks"] = json!([
            {"address":{"kind":"resource","to_display":"aws_cloudwatch_log_metric_filter.giftcard_writes"},"status":"unknown"},
            {"address":{"kind":"resource","to_display":"aws_config_configuration_aggregator.org"},"status":"unknown"},
            passed_check("var", "var.forest_role_arns", 1),
        ]);
        report["resource_changes"] = json!([{
            "address": AWS_BACKUP, "mode": "managed", "type": "aws_backup_global_settings",
            "name": "cross_account", "provider_name": "registry.terraform.io/hashicorp/aws",
            "change": {
                "actions": ["update"], "after_unknown": {},
                "before": {"id": "468540024576", "global_settings": {
                    "isCrossAccountBackupEnabled": "true", "isDelegatedAdministratorEnabled": "false",
                    "isMpaEnabled": "false"
                }},
                "after": {"id": "468540024576", "global_settings": {"isCrossAccountBackupEnabled": "true"}}
            }
        }]);
        report
    }

    #[test]
    fn aws_and_iam_core_proposals_cannot_swap_roots_or_phase_roles() {
        let aws = aws_proposal();
        let iam = proposal();
        for (root, p, dest) in [(Root::Aws, &aws, "aws"), (Root::IamCore, &iam, "iam-core")] {
            let project = format!("infrastructure-{dest}");
            let mut spec = json!({
                "project_id":root.project(), "project":project, "organisation":"understory",
                "git_ref":"refs/heads/main", "repository":format!("https://github.com/understory-io/{project}"),
                "environment_id":uuid::Uuid::now_v7(), "environment":dest, "destination":dest,
                "destination_id":uuid::Uuid::now_v7(), "pipeline_id":uuid::Uuid::now_v7(),
                "approved":{"artifact_id":uuid::Uuid::now_v7(),"files":{"main.tf":"a".repeat(64),".terraform.lock.hcl":"b".repeat(64),"forest/config.json":"c".repeat(64)},
                    "commit":"c".repeat(40),"proposal":p}
            });
            let parse = |spec: &Value| {
                serde_json::from_value::<crate::native_route::Route>(spec.clone()).unwrap()
            };
            parse(&spec).validate().unwrap();
            let foreign = if root == Root::Aws { &iam } else { &aws };
            for field in ["plan_role_arns", "apply_role_arns", "targets"] {
                spec["approved"]["proposal"] = serde_json::to_value(p).unwrap();
                spec["approved"]["proposal"][field] =
                    serde_json::to_value(foreign).unwrap()[field].clone();
                assert!(
                    parse(&spec).validate().is_err(),
                    "{dest} accepted foreign {field}"
                );
            }
            spec["approved"]["proposal"] = serde_json::to_value(p).unwrap();
            spec["approved"]["proposal"]["apply_role_arns"] =
                spec["approved"]["proposal"]["plan_role_arns"].clone();
            assert!(parse(&spec).validate().is_err());
        }
    }

    #[test]
    fn aws_only_resends_the_existing_management_account_backup_setting() {
        let p = aws_proposal();
        p.check_plan(Root::Aws, &aws_report()).unwrap();
        for (path, value) in [
            (
                "/resource_changes/0/address",
                json!("module.other.aws_backup_global_settings.cross_account"),
            ),
            ("/resource_changes/0/change/after/id", json!("175686757891")),
            (
                "/resource_changes/0/change/actions",
                json!(["delete", "create"]),
            ),
            (
                "/resource_changes/0/change/after/global_settings/isCrossAccountBackupEnabled",
                json!("false"),
            ),
            (
                "/resource_changes/0/change/after/global_settings",
                json!({"isCrossAccountBackupEnabled": "true", "isMpaEnabled": "true"}),
            ),
            (
                "/resource_changes/0/change/after_unknown",
                json!({"global_settings":true}),
            ),
            (
                "/resource_changes/0/change/importing",
                json!({"id":"468540024576"}),
            ),
            (
                "/resource_changes/0/previous_address",
                json!("aws_backup_global_settings.old"),
            ),
            ("/output_changes", json!({"out":{"actions":["update"]}})),
            ("/resource_drift", json!([{}])),
            ("/deferred_changes", json!([{}])),
            ("/checks", json!([{"status":"unknown"}])),
            ("/resource_changes", json!([])),
        ] {
            let mut report = aws_report();
            let (parent, key) = path.rsplit_once('/').unwrap();
            report.pointer_mut(parent).unwrap()[key] = value;
            assert!(p.check_plan(Root::Aws, &report).is_err(), "{path}");
        }
        let mut report = aws_report();
        report["resource_changes"]
            .as_array_mut()
            .unwrap()
            .push(json!({
                "address":"aws_organizations_account.other", "mode":"managed",
                "change":{"actions":["update"]}
            }));
        assert!(p.check_plan(Root::Aws, &report).is_err());
    }

    #[test]
    fn targeted_checks_must_match_the_reviewed_inventory_and_outcomes() {
        for (root, proposal, plan) in [
            (Root::Aws, aws_proposal(), aws_report()),
            (Root::IamCore, proposal(), report()),
        ] {
            let refused = |changed: &Value| {
                assert_eq!(
                    proposal.check_plan(root, changed).unwrap_err().0,
                    "unexpected bootstrap check results",
                );
            };
            let mut changed = plan.clone();
            changed.as_object_mut().unwrap().remove("checks");
            refused(&changed);

            let mut changed = plan.clone();
            let checks = changed["checks"].as_array_mut().unwrap();
            checks.push(checks[0].clone());
            refused(&changed);

            let mut changed = plan.clone();
            changed["checks"][0]["address"]["to_display"] = json!("foreign");
            refused(&changed);

            let selected = plan["checks"]
                .as_array()
                .unwrap()
                .iter()
                .position(|row| row["address"]["to_display"] == "var.forest_role_arns")
                .unwrap();
            let mut changed = plan.clone();
            changed["checks"][selected]["instances"][0]["status"] = json!("fail");
            refused(&changed);

            changed["checks"][selected]["status"] = json!("unknown");
            changed["checks"][selected]
                .as_object_mut()
                .unwrap()
                .remove("instances");
            refused(&changed);
        }
    }

    #[test]
    fn partial_plans_and_extra_actions_are_never_proposals() {
        let p = proposal();
        for (key, value) in [
            ("errored", json!(true)),
            ("complete", json!(false)),
            ("deferred_changes", json!([{}])),
            (
                "resource_drift",
                json!([{"address":"module.forest_native_core_dev.aws_iam_role.plan","change":{"actions":["update"]}}]),
            ),
            (
                "checks",
                json!([{"status":"unknown","address":{"kind":"resource","to_display":"aws_iam_user.foreign"},"instances":[{"status":"unknown"}]}]),
            ),
            ("checks", json!([{"status":"unknown"}])),
            ("output_changes", json!({"out":{"actions":["update"]}})),
            ("action_invocations", json!([{}])),
        ] {
            let mut plan = report();
            plan[key] = value;
            assert!(p.check_plan(Root::IamCore, &plan).is_err());
        }
        let mut plan = report();
        plan["resource_changes"].as_array_mut().unwrap().push(json!({
            "address":"aws_iam_role.someone_else", "mode":"managed", "change":{"actions":["update"]}
        }));
        assert!(p.check_plan(Root::IamCore, &plan).is_err());
    }
}
