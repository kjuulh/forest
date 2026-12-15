use std::collections::{BTreeMap, HashMap};

use anyhow::ensure;
use serde::{Deserialize, de::IgnoredAny};
use sha2::{Digest, Sha256};

use super::Approval;

// OpenTofu v1.13.11 internal/command/jsonplan.Plan always writes `errored`;
// it has no `complete` or `deferred_changes`. Admit only that report shape.
// Skip values (which may be sensitive) without materializing a JSON tree.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Report {
    format_version: String,
    terraform_version: String,
    errored: bool,
    resource_changes: Vec<Resource>,
    #[serde(default)]
    output_changes: HashMap<String, Change>,
    #[serde(default)]
    checks: Vec<Check>,
    #[serde(rename = "timestamp")]
    _timestamp: IgnoredAny,
    #[serde(rename = "configuration")]
    _configuration: IgnoredAny,
    #[serde(rename = "planned_values")]
    _planned_values: IgnoredAny,
    #[serde(rename = "variables")]
    _variables: Option<IgnoredAny>,
    #[serde(rename = "prior_state")]
    _prior_state: Option<IgnoredAny>,
    #[serde(rename = "resource_drift")]
    _resource_drift: Option<IgnoredAny>,
    #[serde(rename = "relevant_attributes")]
    _relevant_attributes: Option<IgnoredAny>,
}

#[derive(Deserialize)]
struct Check {
    // Aggregate over all instances of the checkable object.
    status: String,
}

#[derive(Deserialize)]
struct Change {
    actions: Vec<String>,
    importing: Option<IgnoredAny>,
}

#[derive(Deserialize)]
struct Resource {
    address: String,
    mode: String,
    change: Change,
    previous_address: Option<IgnoredAny>,
    deposed: Option<IgnoredAny>,
}

impl Approval {
    pub(super) fn compare(&self, bytes: &[u8]) -> anyhow::Result<String> {
        let report: Report =
            serde_json::from_slice(bytes).map_err(|_| anyhow::anyhow!("invalid preview report"))?;
        ensure!(
            report.format_version == "1.2"
                && report.terraform_version == "1.13.11"
                && !report.errored
                && report.checks.iter().all(|c| c.status == "pass"),
            "unsupported, failed or incomplete preview"
        );
        let core_dev = self.destination == super::core_dev::DESTINATION;
        let mut changes = BTreeMap::new();
        for row in report.resource_changes {
            ensure!(
                !core_dev || !super::core_dev::skipped(&row.address),
                "Core preview contains an accepted unmanaged address"
            );
            ensure!(
                row.previous_address.is_none()
                    && row.deposed.is_none()
                    && row.change.importing.is_none(),
                "unexpected move, deposed object or import"
            );
            let actions = row.change.actions;
            if row.mode == "data" && actions == ["no-op"] {
                continue;
            }
            // A data read left until apply is not a completed refresh.
            ensure!(
                row.mode == "managed"
                    && !row.address.is_empty()
                    && !row.address.contains('\n')
                    && (matches!(actions.as_slice(), [a] if matches!(a.as_str(), "no-op" | "create" | "update" | "delete" | "forget"))
                        || actions == ["delete", "create"]
                        || actions == ["create", "delete"]),
                "unexpected resource or deferred action"
            );
            ensure!(
                changes.insert(row.address, actions).is_none(),
                "duplicate managed address"
            );
        }
        let managed = changes.len();
        let mut hash = Sha256::new();
        for (index, address) in changes.keys().enumerate() {
            if index != 0 {
                hash.update(b"\n");
            }
            hash.update(address.as_bytes());
        }
        changes.retain(|_, actions| actions != &["no-op"]);
        ensure!(
            report
                .output_changes
                .values()
                .all(|c| c.actions == ["no-op"])
                && managed == self.managed
                && format!("{:x}", hash.finalize()) == self.inventory_sha256
                && changes == self.changes,
            "refresh differs from approved inventory or changes; no deployable plan was saved"
        );
        let skipped = if core_dev {
            " 6 accepted skips (2 Upstash databases, 4 Vercel variables; not imported)."
        } else {
            ""
        };
        Ok(format!(
            "Preview only: {managed} managed; approved inventory and actions matched.{skipped} No saved plan.\n{}",
            serde_json::to_string(&self.changes)?
        ))
    }
}
