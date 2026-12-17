use std::collections::HashSet;

use crate::release_pipelines::{PipelineStages, StageConfig};

pub const ADMINS: &str = "admins";

pub const MAX_APPROVERS: usize = 32;

pub fn of_stages(stages: &PipelineStages) -> Vec<(String, &[String])> {
    let mut owners: Vec<(String, &[String])> = stages
        .iter()
        .filter_map(|(id, def)| match &def.config {
            StageConfig::Plan { approvers, .. } if !approvers.is_empty() => {
                Some((format!("stage '{id}'"), approvers.as_slice()))
            }
            _ => None,
        })
        .collect();
    owners.sort_by(|a, b| a.0.cmp(&b.0));
    owners
}

pub fn validate(owner: &str, approvers: &[String]) -> anyhow::Result<()> {
    if approvers.len() > MAX_APPROVERS {
        anyhow::bail!(
            "{owner} names {} approvers; the limit is {MAX_APPROVERS}",
            approvers.len()
        );
    }
    let mut seen = HashSet::new();
    for name in approvers {
        if name.trim().is_empty() || name.trim() != name {
            anyhow::bail!(
                "{owner} names approver '{name}'; an approver is a username or '{ADMINS}'"
            );
        }
        if !seen.insert(name.as_str()) {
            anyhow::bail!("{owner} names approver '{name}' twice");
        }
    }
    Ok(())
}
