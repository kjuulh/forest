use std::{collections::BTreeMap, fmt, marker::PhantomData};

use anyhow::ensure;
use forest_domain::native_route::bootstrap::{Output, Root};
use serde::{
    Deserialize, Deserializer,
    de::{self, IgnoredAny},
};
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
    #[serde(default, deserialize_with = "unique_outputs")]
    output_changes: BTreeMap<String, Change>,
    #[serde(default)]
    checks: Vec<Check>,
    #[serde(rename = "timestamp")]
    _timestamp: IgnoredAny,
    #[serde(rename = "configuration")]
    _configuration: IgnoredAny,
    planned_values: Planned,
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

#[derive(Deserialize)]
struct Planned {
    #[serde(default, deserialize_with = "unique_outputs")]
    outputs: BTreeMap<String, Shape>,
}

// The value and change bodies can contain credentials. Deserialize only type
// metadata, then discard it after comparison.
#[derive(Deserialize)]
struct Shape {
    sensitive: Option<bool>,
    r#type: Option<serde_json::Value>,
}

fn unique_outputs<'de, D, T>(d: D) -> Result<BTreeMap<String, T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    struct Unique<T>(PhantomData<T>);
    impl<'de, T: Deserialize<'de>> de::Visitor<'de> for Unique<T> {
        type Value = BTreeMap<String, T>;

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("one entry per output")
        }

        fn visit_map<M: de::MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
            let mut rows = BTreeMap::new();
            while let Some((name, row)) = map.next_entry()? {
                if rows.insert(name, row).is_some() {
                    return Err(de::Error::custom("duplicate output"));
                }
            }
            Ok(rows)
        }
    }
    d.deserialize_map(Unique(PhantomData))
}

impl Approval {
    fn check_outputs(
        &self,
        changes: &BTreeMap<String, Change>,
        planned: &mut Planned,
    ) -> anyhow::Result<&'static str> {
        let Some(root) = Root::named(&self.destination) else {
            ensure!(
                self.outputs_match(changes),
                "unexpected preview output change"
            );
            return Ok("");
        };
        ensure!(
            changes.len() == planned.outputs.len(),
            "incomplete output inventory"
        );
        let mut rows = Vec::with_capacity(changes.len());
        for (name, shape) in &mut planned.outputs {
            let (Some(change), Some(sensitive), Some(kind)) =
                (changes.get(name), shape.sensitive, shape.r#type.as_mut())
            else {
                anyhow::bail!("missing output shape")
            };
            kind.sort_all_objects();
            rows.push(Output {
                name,
                sensitive,
                actions: &change.actions,
                r#type: kind,
            });
        }
        ensure!(
            self.bootstrap_outputs_sha256
                .as_ref()
                .is_some_and(|expected| root.accepts_outputs(&rows, expected)),
            "bootstrap output inventory differs from the accepted baseline"
        );
        Ok(root.summary())
    }

    pub(super) fn compare(&self, bytes: &[u8]) -> anyhow::Result<String> {
        let mut report: Report =
            serde_json::from_slice(bytes).map_err(|_| anyhow::anyhow!("invalid preview report"))?;
        ensure!(
            report.format_version == "1.2"
                && report.terraform_version == "1.13.11"
                && !report.errored
                && report.checks.iter().all(|c| c.status == "pass"),
            "unsupported, failed or incomplete preview"
        );
        let core = super::core_destination(&self.destination);
        let mut changes = BTreeMap::new();
        for row in report.resource_changes {
            ensure!(
                !core || !super::core_dev::skipped(&row.address),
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
        let outputs = self.check_outputs(&report.output_changes, &mut report.planned_values)?;
        ensure!(
            managed == self.managed
                && format!("{:x}", hash.finalize()) == self.inventory_sha256
                && changes == self.changes,
            "refresh differs from approved inventory or changes; no deployable plan was saved"
        );
        let skipped = if core {
            " 6 accepted skips (2 Upstash databases, 4 Vercel variables; not imported)."
        } else {
            ""
        };
        Ok(format!(
            "Preview only: {managed} managed; approved inventory and actions matched.{skipped}{outputs} No saved plan.\n{}",
            serde_json::to_string(&self.changes)?
        ))
    }

    fn outputs_match(&self, outputs: &BTreeMap<String, Change>) -> bool {
        let platform = matches!(self.destination.as_str(), "platform-dev" | "platform-prod");
        let tunnels = ["tunnel_auth_host", "tunnel_domain"];
        // The two Platform outputs are a parity-only exception. Never accept
        // changes to resources on that basis; the exact resource map is checked above.
        if platform && !tunnels.iter().all(|name| outputs.contains_key(*name)) {
            return false;
        }
        outputs.iter().all(|(name, change)| {
            change.importing.is_none()
                && if platform && tunnels.contains(&name.as_str()) {
                    change.actions == ["create"]
                } else {
                    change.actions == ["no-op"]
                }
        })
    }
}
