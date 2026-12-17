//! Direct release selection over the manifest's deployment declarations and
//! the organisation's destination candidates. The caller supplies the same
//! candidate filtering as the live read and owns all I/O and logging.

use std::collections::{BTreeMap, BTreeSet};

pub const TERRAFORM: &str = "forest/terraform@1";

#[derive(Debug, thiserror::Error)]
#[error("release_refused: {0}")]
pub struct ReleaseRefused(pub &'static str);

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct ReleaseNotFound(pub String);

#[cfg(test)]
mod tests;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct DeploymentItem {
    pub env: String,
    pub destination: String,
    #[serde(default)]
    pub destination_type: String,
    #[serde(default)]
    pub config: Option<serde_json::Value>,
}

#[derive(Clone, Copy)]
pub struct Target<'a> {
    pub environment: &'a str,
    pub name: &'a str,
    pub kind: &'a str,
}

pub enum SelectionNotice<'a> {
    ExplicitOverride(Target<'a>),
    UnmatchedDeclaration {
        environment: &'a str,
        selector: &'a str,
        kind: &'a str,
    },
    UndeclaredKind(Target<'a>),
    UnrenderedKind(Target<'a>),
}

#[derive(Debug)]
pub enum DirectRouteError {
    MissingNamed(Vec<String>),
    NoCandidates,
    NoDeclaredMatch(String),
}

/// The supplied candidates are already filtered by organisation and by the
/// explicitly requested names (when present) or environments. Explicit names
/// override declarations; implicit targets narrow independently by environment.
/// Preserve candidate order within each environment and use name order between
/// environments, as the live path does.
pub fn select_direct<T>(
    candidates: Vec<T>,
    names: &[String],
    declared: &[DeploymentItem],
    target: impl Fn(&T) -> Target<'_>,
    mut notice: impl FnMut(SelectionNotice<'_>),
) -> Result<Vec<T>, DirectRouteError> {
    if !names.is_empty() {
        return select_named(candidates, names, declared, target, notice);
    }
    if candidates.is_empty() {
        return Err(DirectRouteError::NoCandidates);
    }
    let mut by_environment: BTreeMap<String, Vec<T>> = BTreeMap::new();
    for candidate in candidates {
        by_environment
            .entry(target(&candidate).environment.to_owned())
            .or_default()
            .push(candidate);
    }
    let mut selected = Vec::new();
    for (environment, candidates) in by_environment {
        let narrowed = narrow_to_declared(
            candidates,
            declared,
            &environment,
            |value| {
                let target = target(value);
                (target.name, target.kind)
            },
            &mut notice,
        )
        .map_err(DirectRouteError::NoDeclaredMatch)?;
        selected.extend(narrowed);
    }
    Ok(selected)
}

fn select_named<T>(
    candidates: Vec<T>,
    names: &[String],
    declared: &[DeploymentItem],
    target: impl Fn(&T) -> Target<'_>,
    mut notice: impl FnMut(SelectionNotice<'_>),
) -> Result<Vec<T>, DirectRouteError> {
    let found: BTreeSet<&str> = candidates
        .iter()
        .map(|candidate| target(candidate).name)
        .collect();
    let missing: Vec<String> = names
        .iter()
        .filter(|name| !found.contains(name.as_str()))
        .cloned()
        .collect();
    if !missing.is_empty() {
        return Err(DirectRouteError::MissingNamed(missing));
    }
    for candidate in &candidates {
        let target = target(candidate);
        if declared.iter().any(|item| item.env == target.environment)
            && !declared
                .iter()
                .any(|item| selects(item, target.name, target.kind))
        {
            notice(SelectionNotice::ExplicitOverride(target));
        }
    }
    Ok(candidates)
}

pub fn matches(pattern: &str, name: &str) -> bool {
    if pattern.is_empty() {
        return false;
    }
    match regex::Regex::new(pattern) {
        Ok(regex) => regex.is_match(name),
        Err(_) => pattern == name,
    }
}

pub fn type_matches(declared: &str, actual: &str) -> bool {
    let declared = declared.trim();
    let actual = actual.trim();
    declared.is_empty() || actual.is_empty() || declared == actual
}

pub fn selects(item: &DeploymentItem, name: &str, kind: &str) -> bool {
    matches(&item.destination, name) && type_matches(&item.destination_type, kind)
}

pub fn narrow_to_declared<T>(
    candidates: Vec<T>,
    items: &[DeploymentItem],
    environment: &str,
    describe: impl Fn(&T) -> (&str, &str),
    mut notice: impl FnMut(SelectionNotice<'_>),
) -> Result<Vec<T>, String> {
    let declared: Vec<_> = items
        .iter()
        .filter(|item| item.env == environment)
        .collect();
    if declared.is_empty() {
        return narrow_undeclared(candidates, items, environment, describe, notice);
    }
    for item in &declared {
        if !candidates.iter().any(|candidate| {
            let (name, kind) = describe(candidate);
            selects(item, name, kind)
        }) {
            notice(SelectionNotice::UnmatchedDeclaration {
                environment,
                selector: &item.destination,
                kind: &item.destination_type,
            });
        }
    }
    let available: Vec<String> = candidates
        .iter()
        .map(|candidate| describe_one(describe(candidate)))
        .collect();
    let mut wrong_kind = Vec::new();
    let selected: Vec<T> = candidates
        .into_iter()
        .filter(|candidate| {
            let (name, kind) = describe(candidate);
            if declared.iter().any(|item| selects(item, name, kind)) {
                return true;
            }
            if declared.iter().any(|item| matches(&item.destination, name)) {
                notice(SelectionNotice::UndeclaredKind(Target {
                    environment,
                    name,
                    kind,
                }));
                wrong_kind.push(format!("{name} ({kind})"));
            }
            false
        })
        .collect();
    if !selected.is_empty() {
        return Ok(selected);
    }
    let selectors: Vec<_> = declared
        .iter()
        .map(|item| describe_one((&item.destination, &item.destination_type)))
        .collect();
    let count = match available.len() {
        1 => "1 destination".to_string(),
        n => format!("{n} destinations"),
    };
    let mut reason = format!(
        "environment '{environment}' holds {count} ({}), and this project declared [{}] for it, which match none of them",
        available.join(", "),
        selectors.join(", ")
    );
    if !wrong_kind.is_empty() {
        reason.push_str(&format!(
            " — {} match by name but are of a type this project declares nothing for",
            wrong_kind.join(", ")
        ));
    }
    Err(reason)
}

fn narrow_undeclared<T>(
    candidates: Vec<T>,
    items: &[DeploymentItem],
    environment: &str,
    describe: impl Fn(&T) -> (&str, &str),
    mut notice: impl FnMut(SelectionNotice<'_>),
) -> Result<Vec<T>, String> {
    let Some(rendered) = rendered_types(items) else {
        return Ok(candidates);
    };
    let available: Vec<String> = candidates
        .iter()
        .map(|candidate| describe_one(describe(candidate)))
        .collect();
    let selected: Vec<T> = candidates
        .into_iter()
        .filter(|candidate| {
            let (name, kind) = describe(candidate);
            let keep = rendered.iter().any(|rendered| type_matches(rendered, kind));
            if !keep {
                notice(SelectionNotice::UnrenderedKind(Target {
                    environment,
                    name,
                    kind,
                }));
            }
            keep
        })
        .collect();
    if selected.is_empty() && !available.is_empty() {
        return Err(format!(
            "this project declares no destinations for environment '{environment}', and none of what it holds ({}) is of a type the artifact renders ({})",
            available.join(", "),
            rendered.into_iter().collect::<Vec<_>>().join(", ")
        ));
    }
    Ok(selected)
}

pub fn rendered_types(items: &[DeploymentItem]) -> Option<BTreeSet<&str>> {
    if items.is_empty()
        || items
            .iter()
            .any(|item| item.destination_type.trim().is_empty())
    {
        return None;
    }
    Some(
        items
            .iter()
            .map(|item| item.destination_type.trim())
            .collect(),
    )
}

pub fn widened_by_new_destination(
    items: Option<&[DeploymentItem]>,
    environment: &str,
    kind: &str,
) -> bool {
    let Some(items) = items else { return true };
    if items.iter().any(|item| item.env == environment) {
        return false;
    }
    rendered_types(items)
        .is_none_or(|rendered| rendered.iter().any(|rendered| type_matches(rendered, kind)))
}

fn describe_one((name, kind): (&str, &str)) -> String {
    if kind.is_empty() {
        name.to_string()
    } else {
        format!("{name} ({kind})")
    }
}
