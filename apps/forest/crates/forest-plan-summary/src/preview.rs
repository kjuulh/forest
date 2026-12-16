//! Opt-in display for the private PR pilot, separate from the opaque worker wire.
//! Only OpenTofu's human display is redacted. Never format values from show -json.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

use hcl_edit::expr::{Expression, TraversalOperator};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{PlanAction, resource_action};

const RESOURCE_BYTES: usize = 4096;
const DESTINATION_BYTES: usize = 12 * 1024;
const CUT: &str = "\n    … (resource truncated)\n";

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PreviewDiff {
    text: String,
    truncated: bool,
    incomplete: bool,
    warnings: usize,
}

impl PreviewDiff {
    /// `display` is the grant-masked, no-colour output of the successful plan.
    /// `plan` is the same saved plan, validated by `summarize_plan`.
    pub fn from_masked_plan(display: &str, plan: &Value, mut log: impl FnMut(&str)) -> Self {
        let changes = plan["resource_changes"]
            .as_array()
            .map_or(&[][..], Vec::as_slice);
        let private = private_strings(changes);
        let mut pending = HashMap::new();
        for resource in changes {
            if let Ok((Some(action), _)) = resource_action(resource)
                && let Some(address) = resource["address"].as_str()
            {
                let identity = match resource["deposed"].as_str() {
                    Some(key) if !key.is_empty() => {
                        Cow::Owned(format!("{address} (deposed object {key})"))
                    }
                    _ => Cow::Borrowed(address),
                };
                pending
                    .entry(identity)
                    .and_modify(|entry| *entry = None)
                    .or_insert(Some((resource, action)));
            }
        }
        let mut diff = Self {
            warnings: display
                .lines()
                .filter(|s| s.starts_with("Warning:"))
                .count(),
            ..Self::default()
        };
        for (header, block) in resources(display) {
            let matched = header.rmatch_indices(' ').find_map(|(end, _)| {
                let key = &header[..end];
                if header[end..].starts_with(" (deposed object ") {
                    return None;
                }
                let (resource, action) = (*pending.get(key)?)?;
                matches_action(block, resource, action).then_some((key, resource, action))
            });
            let Some((key, resource, action)) = matched else {
                diff.incomplete = true;
                continue;
            };
            pending.remove(key);
            // A provider can copy a sensitive input to an unmarked computed
            // field. Withhold that body rather than guessing how OpenTofu
            // escaped it (heredoc, jsonencode, interpolations, etc.).
            let hidden;
            let block = if repeats_private(&resource["change"], &private) {
                let first = block.lines().next().unwrap_or_default();
                hidden = format!("{first}\n        # (sensitive attributes hidden)\n    }}\n");
                &hidden
            } else {
                block
            };
            log(block);
            // Do not republish arbitrary header text (it may contain an import
            // ID or an old address). Use only the address matched to this row.
            let address =
                if address_is_private(key, resource["address"].as_str().unwrap(), &private) {
                    "(sensitive address hidden)"
                } else {
                    key
                };
            let note = match action {
                PlanAction::Forget => {
                    " will be removed from OpenTofu state without being destroyed"
                }
                PlanAction::ForgetThenCreate => {
                    " will be forgotten and recreated without destroying the old instance"
                }
                _ => "",
            };
            diff.push(address, note, block);
        }
        diff.incomplete |= !pending.is_empty();
        diff
    }

    fn push(&mut self, address: &str, note: &str, block: &str) {
        let limit = (DESTINATION_BYTES - self.text.len()).min(RESOURCE_BYTES);
        let heading = "  # ".len() + address.len() + note.len() + "\n".len();
        let body_limit = if heading + block.len() <= limit {
            block.len()
        } else {
            self.truncated = true;
            let Some(remaining) = limit.checked_sub(heading + CUT.len()) else {
                return;
            };
            block.floor_char_boundary(remaining)
        };
        self.text.push_str("  # ");
        self.text.push_str(address);
        self.text.push_str(note);
        self.text.push('\n');
        self.text.push_str(&block[..body_limit]);
        if body_limit < block.len() {
            self.text.push_str(CUT);
        }
    }

    pub fn read(json: &str) -> Option<Self> {
        if json.len() > 2 * DESTINATION_BYTES + 256 {
            return None;
        }
        let diff: Self = serde_json::from_str(json).ok()?;
        (diff.text.len() <= DESTINATION_BYTES).then_some(diff)
    }

    pub fn text(&self) -> &str {
        &self.text
    }
    pub fn truncated(&self) -> bool {
        self.truncated
    }
    pub fn incomplete(&self) -> bool {
        self.incomplete
    }
    pub fn warnings(&self) -> usize {
        self.warnings
    }
}

const SIDES: [(&str, &str); 2] = [("before", "before_sensitive"), ("after", "after_sensitive")];

fn private_strings(changes: &[Value]) -> HashSet<&str> {
    let mut private = HashSet::new();
    let mut collect = |s, marked| {
        if marked {
            private.insert(s);
        }
        false
    };
    for resource in changes {
        let change = &resource["change"];
        strings(&change["importing"], &Value::Bool(true), &mut collect);
        for (side, mask) in SIDES {
            strings(&change[side], &change[mask], &mut collect);
        }
    }
    private
}

fn address_is_private(header: &str, address: &str, private: &HashSet<&str>) -> bool {
    let contains_private = |s: &str| private.iter().any(|secret| s.contains(secret));
    if contains_private(header) {
        return true;
    }
    if private.is_empty() || !address.contains("[\"") {
        return false;
    }
    // Parse the address rather than matching encoded text: HCL escapes both
    // quoted strings and template introducers in module and resource keys.
    let Ok(Expression::Traversal(traversal)) = address.parse() else {
        return true;
    };
    traversal
        .operators
        .iter()
        .any(|operator| match &**operator {
            TraversalOperator::Index(Expression::String(key)) => contains_private(key),
            TraversalOperator::Index(Expression::Number(_)) => false,
            TraversalOperator::Index(_) => true,
            _ => false,
        })
}

fn repeats_private(change: &Value, private: &HashSet<&str>) -> bool {
    !private.is_empty()
        && SIDES.iter().any(|&(side, mask)| {
            strings(&change[side], &change[mask], &mut |s, marked| {
                !marked && private.iter().any(|secret| s.contains(secret))
            })
        })
}

fn strings<'a>(
    value: &'a Value,
    mask: &Value,
    visit: &mut impl FnMut(&'a str, bool) -> bool,
) -> bool {
    let all = mask == true;
    match value {
        Value::Object(map) => map.iter().any(|(key, child)| {
            (!all && visit(key, false))
                || strings(child, if all { mask } else { &mask[key] }, visit)
        }),
        Value::Array(values) => values
            .iter()
            .enumerate()
            .any(|(i, child)| strings(child, if all { mask } else { &mask[i] }, visit)),
        Value::String(s) if !s.is_empty() => visit(s, all),
        _ => false,
    }
}

fn resource_header(line: &str) -> Option<(&str, &str)> {
    let (prefix, body) = line.split_once("resource ")?;
    (body.starts_with('"')
        && matches!(
            prefix,
            "    " | "  + " | "  ~ " | "  - " | "-/+ " | "+/- " | "  . " | "  ./+ "
        ))
    .then_some((prefix, body))
}

fn matches_action(block: &str, resource: &Value, action: PlanAction) -> bool {
    let Some((prefix, body)) = resource_header(block) else {
        return false;
    };
    let action_matches = match action {
        PlanAction::Replace => matches!(prefix, "-/+ " | "+/- "),
        PlanAction::Import => prefix == "    ",
        PlanAction::Create => prefix == "  + ",
        PlanAction::Update => prefix == "  ~ ",
        PlanAction::Delete => prefix == "  - ",
        PlanAction::Forget => prefix == "  . ",
        PlanAction::ForgetThenCreate => prefix == "  ./+ ",
    };
    action_matches && body.starts_with(&format!("{} {} {{", resource["type"], resource["name"]))
}

// Only the action section, never refresh/drift, outputs or diagnostics.
// Nested blocks are indented beyond the root brace.
fn resources(display: &str) -> impl Iterator<Item = (&str, &str)> {
    let mut rest = display
        .split_once("OpenTofu will perform the following actions:\n")
        .and_then(|(_, actions)| actions.split_once("\nPlan: "))
        .map_or("", |(actions, _)| actions);
    std::iter::from_fn(move || {
        let mut header = None;
        while let Some((line, tail)) = rest.split_once('\n') {
            let start = rest;
            rest = tail;
            if line.is_empty() {
                header = None;
            } else if header.is_none()
                && let Some(address) = line.strip_prefix("  # ")
            {
                header = Some(address);
            }
            if resource_header(line).is_some() {
                let end = if line.ends_with(" {}") {
                    line.len() + 1
                } else {
                    start.find("\n    }\n")? + "\n    }\n".len()
                };
                let (block, tail) = start.split_at(end);
                rest = tail;
                return Some((header?, block));
            }
        }
        None
    })
}

#[cfg(test)]
mod tests;
