//! Public summaries never retain plan values or raw addresses. A caller may
//! supply operator-approved display labels; every identity remains keyed and
//! opaque because even Terraform instance keys can contain credentials.

pub mod apply;
pub mod preview;
mod worker_wire;
pub use worker_wire::read_opaque_worker_summary;

use std::{collections::BTreeMap, fmt};

use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::Sha256;

const MAX_CHANGES: usize = 100;
const MAX_LABEL_BYTES: usize = 128;

/// Terraform-style totals: replacements contribute to both added and destroyed;
/// imports are independent of their accompanying resource action.
#[derive(Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlanCounts {
    pub imported: usize,
    pub added: usize,
    pub changed: usize,
    pub destroyed: usize,
    pub replaced: usize,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub forgotten: usize,
    #[serde(default, skip_serializing_if = "is_zero")]
    forgotten_and_created: usize,
}

impl fmt::Display for PlanCounts {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "Plan: {} to add, {} to change, {} to destroy; {} to forget, {} to replace.",
            self.added, self.changed, self.destroyed, self.forgotten, self.replaced,
        )
    }
}

fn is_zero(count: &usize) -> bool {
    *count == 0
}

/// Only supported resource mutations reach a public summary. Reads are omitted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanAction {
    Import,
    Create,
    Update,
    Delete,
    Replace,
    Forget,
    ForgetThenCreate,
}

/// The address is an opaque tenant-keyed fingerprint, optionally prefixed by an
/// explicitly approved static label, never a plan-supplied name.
#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct PublishedChange {
    pub action: PlanAction,
    pub importing: bool,
    address: String,
}

impl PublishedChange {
    pub fn address(&self) -> &str {
        &self.address
    }
}

/// Full-plan counts with at most 100 bounded public identities. Construction is
/// restricted to the reducer so deserialised plan text cannot bypass redaction.
#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct PublicPlanSummary {
    counts: PlanCounts,
    changes: Vec<PublishedChange>,
    omitted_changes: usize,
}

impl PublicPlanSummary {
    pub fn counts(&self) -> &PlanCounts {
        &self.counts
    }

    pub fn changes(&self) -> &[PublishedChange] {
        &self.changes
    }

    pub fn omitted_changes(&self) -> usize {
        self.omitted_changes
    }

    fn record(&mut self, action: PlanAction, importing: bool) {
        self.counts.imported += usize::from(importing);
        match action {
            PlanAction::Import => {}
            PlanAction::Create => self.counts.added += 1,
            PlanAction::Update => self.counts.changed += 1,
            PlanAction::Delete => self.counts.destroyed += 1,
            PlanAction::Forget => self.counts.forgotten += 1,
            PlanAction::ForgetThenCreate => {
                self.counts.forgotten += 1;
                self.counts.added += 1;
                self.counts.forgotten_and_created += 1;
            }
            PlanAction::Replace => {
                self.counts.added += 1;
                self.counts.destroyed += 1;
                self.counts.replaced += 1;
            }
        }
    }
}

/// Errors deliberately contain no strings from a plan, including its schema or
/// action names: callers may publish these categories without leaking values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SummaryError {
    UnsupportedFormat,
    InvalidPlan,
    UnsupportedAction,
    UnsuccessfulPlan,
}

impl fmt::Display for SummaryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::UnsupportedFormat => "unsupported plan format",
            Self::InvalidPlan => "plan summary unavailable",
            Self::UnsupportedAction => "unsupported plan action",
            Self::UnsuccessfulPlan => "plan did not complete successfully",
        })
    }
}

impl std::error::Error for SummaryError {}

/// Reduces `show -json` without copying values, import IDs, diagnostics or raw
/// addresses. `address_key` must be a stable secret unique to the organisation.
/// `approved_labels` is operator-owned disclosure policy, never derived from
/// untrusted PR input; absent or invalid labels produce opaque identities only.
/// Missing/unknown action schemas fail closed, never become a no-change result.
pub fn summarize_plan(
    plan: &Value,
    address_key: &[u8; 32],
    approved_labels: &BTreeMap<String, String>,
) -> Result<PublicPlanSummary, SummaryError> {
    validate_format(plan)?;
    validate_plan(plan)?;
    let mut summary = PublicPlanSummary {
        counts: PlanCounts::default(),
        changes: Vec::new(),
        omitted_changes: 0,
    };
    let Some(resources) = plan.get("resource_changes") else {
        return Ok(summary);
    };
    for resource in resources.as_array().ok_or(SummaryError::InvalidPlan)? {
        let address = resource
            .get("address")
            .and_then(Value::as_str)
            .filter(|address| !address.trim().is_empty())
            .ok_or(SummaryError::InvalidPlan)?;
        let (action, importing) = resource_action(resource)?;
        let Some(action) = action else { continue };
        summary.record(action, importing);
        if summary.changes.len() == MAX_CHANGES {
            summary.omitted_changes += 1;
            continue;
        }
        summary.changes.push(PublishedChange {
            action,
            importing,
            address: public_address(address, address_key, approved_labels),
        });
    }
    Ok(summary)
}

fn validate_format(plan: &Value) -> Result<(), SummaryError> {
    let version = plan
        .get("format_version")
        .and_then(Value::as_str)
        .ok_or(SummaryError::UnsupportedFormat)?;
    match version.split_once('.') {
        Some(("1", minor)) if !minor.is_empty() && minor.bytes().all(|b| b.is_ascii_digit()) => {
            Ok(())
        }
        _ => Err(SummaryError::UnsupportedFormat),
    }
}

fn validate_plan(plan: &Value) -> Result<(), SummaryError> {
    for name in ["planned_values", "configuration"] {
        if !plan.get(name).is_some_and(Value::is_object) {
            return Err(SummaryError::InvalidPlan);
        }
    }
    validate_status(plan.get("errored"), true)?;
    validate_status(plan.get("complete"), false)?;
    match plan.get("deferred_changes") {
        None => Ok(()),
        Some(Value::Array(changes)) if changes.is_empty() => Ok(()),
        Some(Value::Array(_)) => Err(SummaryError::UnsuccessfulPlan),
        Some(_) => Err(SummaryError::InvalidPlan),
    }
}

fn validate_status(value: Option<&Value>, unsuccessful: bool) -> Result<(), SummaryError> {
    match value {
        None => Ok(()),
        Some(Value::Bool(value)) if *value == unsuccessful => Err(SummaryError::UnsuccessfulPlan),
        Some(Value::Bool(_)) => Ok(()),
        Some(_) => Err(SummaryError::InvalidPlan),
    }
}

fn importing(change: &Value) -> Result<bool, SummaryError> {
    match change.get("importing") {
        None | Some(Value::Null) => Ok(false),
        Some(Value::Object(import)) => {
            let has_id = import
                .get("id")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.is_empty());
            let has_identity = import
                .get("identity")
                .and_then(Value::as_object)
                .is_some_and(|m| !m.is_empty());
            if has_id || has_identity {
                Ok(true)
            } else {
                Err(SummaryError::InvalidPlan)
            }
        }
        Some(_) => Err(SummaryError::InvalidPlan),
    }
}

fn resource_action(resource: &Value) -> Result<(Option<PlanAction>, bool), SummaryError> {
    let change = resource.get("change").ok_or(SummaryError::InvalidPlan)?;
    let importing = importing(change)?;
    let actions = change
        .get("actions")
        .and_then(Value::as_array)
        .ok_or(SummaryError::InvalidPlan)?;
    let action = planned_action(actions, importing)?;
    Ok((action, importing))
}

fn planned_action(actions: &[Value], importing: bool) -> Result<Option<PlanAction>, SummaryError> {
    match actions {
        [Value::String(action)] => single_action(action, importing),
        [Value::String(a), Value::String(b)] => match (a.as_str(), b.as_str()) {
            ("create", "delete") | ("delete", "create") => Ok(Some(PlanAction::Replace)),
            ("forget", "create") => Ok(Some(PlanAction::ForgetThenCreate)),
            _ => Err(SummaryError::UnsupportedAction),
        },
        _ => Err(SummaryError::UnsupportedAction),
    }
}

fn single_action(action: &str, importing: bool) -> Result<Option<PlanAction>, SummaryError> {
    match action {
        "no-op" if importing => Ok(Some(PlanAction::Import)),
        "read" if importing => Err(SummaryError::InvalidPlan),
        "no-op" | "read" => Ok(None),
        "create" => Ok(Some(PlanAction::Create)),
        "update" => Ok(Some(PlanAction::Update)),
        "delete" => Ok(Some(PlanAction::Delete)),
        "forget" => Ok(Some(PlanAction::Forget)),
        _ => Err(SummaryError::UnsupportedAction),
    }
}

fn public_address(
    address: &str,
    key: &[u8; 32],
    approved_labels: &BTreeMap<String, String>,
) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC accepts keys of any length");
    mac.update(b"forest.pr-address.v1\0");
    mac.update(address.as_bytes());
    let label = approved_labels
        .get(address)
        .filter(|label| valid_label(label))
        .map_or("resource", String::as_str);
    format!("{label}#{:x}", mac.finalize().into_bytes())
}

fn valid_label(label: &str) -> bool {
    !label.is_empty()
        && label.len() <= MAX_LABEL_BYTES
        && label
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

#[cfg(test)]
mod tests;
