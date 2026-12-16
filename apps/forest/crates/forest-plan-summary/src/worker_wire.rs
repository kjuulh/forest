//! Preview workers transfer only the opaque public projection. The caller must
//! authenticate the worker and check the execution's pinned inputs separately.

use serde::Deserialize;

use super::{
    MAX_CHANGES, PlanAction, PlanCounts, PublicPlanSummary, PublishedChange, SummaryError,
};

const MAX_WIRE_BYTES: usize = 16 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WireSummary {
    counts: PlanCounts,
    changes: Vec<WireChange>,
    omitted_changes: usize,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WireChange {
    action: PlanAction,
    importing: bool,
    address: String,
}

/// Rebuild a renderer input from an authenticated preview worker's public
/// summary. PR workers use no human-readable labels. Reject any other fields,
/// address form, invalid action totals, or unbounded response before publishing.
pub fn read_opaque_worker_summary(bytes: &[u8]) -> Result<PublicPlanSummary, SummaryError> {
    if bytes.len() > MAX_WIRE_BYTES {
        return Err(SummaryError::InvalidPlan);
    }
    let wire: WireSummary = serde_json::from_slice(bytes).map_err(|_| SummaryError::InvalidPlan)?;
    let visible = wire.changes.len();
    if visible > MAX_CHANGES
        || (wire.omitted_changes > 0 && visible != MAX_CHANGES)
        || visible.checked_add(wire.omitted_changes).is_none()
    {
        return Err(SummaryError::InvalidPlan);
    }
    let mut result = PublicPlanSummary {
        counts: PlanCounts::default(),
        changes: Vec::with_capacity(wire.changes.len()),
        omitted_changes: wire.omitted_changes,
    };
    for change in wire.changes {
        if change.action == PlanAction::Import && !change.importing {
            return Err(SummaryError::InvalidPlan);
        }
        let is_opaque = change
            .address
            .strip_prefix("resource#")
            .is_some_and(|identity| {
                identity.len() == 64
                    && identity
                        .bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            });
        if !is_opaque {
            return Err(SummaryError::InvalidPlan);
        }
        result.record(change.action, change.importing);
        result.changes.push(PublishedChange {
            action: change.action,
            importing: change.importing,
            address: change.address,
        });
    }
    if accounts_for(&wire.counts, &result.counts, wire.omitted_changes) != Some(true) {
        return Err(SummaryError::InvalidPlan);
    }
    result.counts = wire.counts;
    Ok(result)
}

fn accounts_for(full: &PlanCounts, visible: &PlanCounts, omitted: usize) -> Option<bool> {
    let replaced = full.replaced.checked_sub(visible.replaced)?;
    let forgotten_and_created = full
        .forgotten_and_created
        .checked_sub(visible.forgotten_and_created)?;
    let added = full
        .added
        .checked_sub(visible.added)?
        .checked_sub(replaced)?
        .checked_sub(forgotten_and_created)?;
    let destroyed = full
        .destroyed
        .checked_sub(visible.destroyed)?
        .checked_sub(replaced)?;
    let changed = full.changed.checked_sub(visible.changed)?;
    let forgotten = full.forgotten.checked_sub(visible.forgotten)?;
    forgotten.checked_sub(forgotten_and_created)?;
    let imported = full.imported.checked_sub(visible.imported)?;
    let mutations = replaced
        .checked_add(added)?
        .checked_add(destroyed)?
        .checked_add(changed)?
        .checked_add(forgotten)?;
    // Every other omitted row is an import-only operation. Imports may
    // also accompany a mutation, but each row accounts for at most one.
    let import_only = omitted.checked_sub(mutations)?;
    Some((import_only..=omitted).contains(&imported))
}

#[cfg(test)]
mod tests;
