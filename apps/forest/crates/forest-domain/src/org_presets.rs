use std::collections::BTreeSet;

use serde_json::Value;
use uuid::Uuid;

use crate::preset_selection::ProjectSelector;

pub mod rules;

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct DesiredMaterialization {
    pub project_id: Uuid,
    pub resource_type: String,
    pub resource_name: String,
}

impl DesiredMaterialization {
    pub fn new(project_id: Uuid, resource_type: &str, resource_name: &str) -> Self {
        Self {
            project_id,
            resource_type: resource_type.into(),
            resource_name: resource_name.into(),
        }
    }
}

#[derive(Default)]
pub struct DesiredPreset {
    pub matching_projects: Vec<Uuid>,
    pub resources: BTreeSet<DesiredMaterialization>,
}

impl DesiredPreset {
    pub fn plan<'a>(
        selector: &ProjectSelector,
        projects: impl Iterator<Item = (Uuid, &'a str, &'a Value)>,
        resources: impl Iterator<Item = (&'a str, &'a str)> + Clone,
    ) -> Result<Self, regex::Error> {
        let mut plan = Self::default();
        for (project_id, project, metadata) in projects {
            if selector.matches(project, metadata)? {
                plan.matching_projects.push(project_id);
                plan.resources.extend(
                    resources
                        .clone()
                        .map(|(kind, name)| DesiredMaterialization::new(project_id, kind, name)),
                );
            }
        }
        Ok(plan)
    }
}
