mod resources;

use std::collections::BTreeSet;

use anyhow::Context;
use forest_domain::org_presets::{DesiredMaterialization, rules::OrgRuleSetRecord};
use forest_persistence::repositories::org_presets::{self, PresetProject};
use forest_pipeline::{CommandBatch, CommandPipeline};
use uuid::Uuid;

#[derive(Clone)]
pub struct ReconcileProjectPresets {
    pipeline: CommandPipeline,
}

impl ReconcileProjectPresets {
    pub fn new(pipeline: CommandPipeline) -> Self {
        Self { pipeline }
    }

    pub async fn handle(&self, organisation: &str, project: &str) -> anyhow::Result<()> {
        let mut batch = self.pipeline.batch().await?;
        let Some(row) =
            org_presets::project_for_update(batch.connection(), organisation, project).await?
        else {
            return Ok(());
        };
        self.apply_in(&mut batch, organisation, &row).await?;
        batch.commit().await?;
        Ok(())
    }

    /// The caller holds the project row lock, so the plan sees its own metadata update or the latest committed tags.
    pub async fn apply_in(
        &self,
        batch: &mut CommandBatch<'_>,
        organisation: &str,
        project: &PresetProject,
    ) -> anyhow::Result<()> {
        let rules = org_presets::list(batch.connection(), organisation).await?;
        let plans = rules
            .iter()
            .map(|rule| {
                rule.plan_project(project.id, &project.project, &project.metadata)
                    .with_context(|| {
                        format!(
                            "reconcile organisation rule set {organisation}/{} for project {}",
                            rule.name, project.project
                        )
                    })
            })
            .collect::<anyhow::Result<Vec<_>>>()?;

        // A stale preset can hold a name that an incoming preset needs to create.
        for (rule, plan) in rules.iter().zip(&plans) {
            Self::cleanup(batch, rule.id, project.id, &plan.resources)
                .await
                .with_context(|| format!("clean up rule set '{}'", rule.name))?;
        }
        for (rule, plan) in rules.iter().zip(plans) {
            if !plan.matching_projects.is_empty() {
                resources::apply(batch, rule, project.id)
                    .await
                    .with_context(|| format!("apply rule set '{}'", rule.name))?;
            }
        }
        Ok(())
    }

    pub(super) async fn rule_set(
        &self,
        organisation: &str,
        id: Uuid,
    ) -> anyhow::Result<OrgRuleSetRecord> {
        let mut batch = self.pipeline.batch().await?;
        let projects = org_presets::projects_for_update(batch.connection(), organisation).await?;
        let rule = org_presets::get(batch.connection(), id)
            .await?
            .context("organisation rule set not found")?;
        for project in projects {
            let plan = rule.plan_project(project.id, &project.project, &project.metadata)?;
            if !plan.matching_projects.is_empty() {
                resources::apply(&mut batch, &rule, project.id).await?;
            }
            Self::cleanup(&mut batch, id, project.id, &plan.resources).await?;
        }
        batch.commit().await?;
        Ok(rule)
    }

    pub(super) async fn delete_rule_set(
        &self,
        organisation: &str,
        name: &str,
    ) -> anyhow::Result<()> {
        let mut batch = self.pipeline.batch().await?;
        let projects = org_presets::projects_for_update(batch.connection(), organisation).await?;
        let id = org_presets::id(batch.connection(), organisation, name).await?;
        let desired = BTreeSet::new();
        for project in projects {
            Self::cleanup(&mut batch, id, project.id, &desired)
                .await
                .context("delete organisation rule set materializations")?;
        }
        org_presets::delete(batch.connection(), organisation, name).await?;
        batch.commit().await?;
        Ok(())
    }

    async fn cleanup(
        batch: &mut CommandBatch<'_>,
        rule_set_id: Uuid,
        project_id: Uuid,
        desired: &BTreeSet<DesiredMaterialization>,
    ) -> anyhow::Result<()> {
        for record in
            org_presets::materializations(batch.connection(), rule_set_id, project_id).await?
        {
            let key = DesiredMaterialization::new(
                project_id,
                &record.resource_type,
                &record.resource_name,
            );
            if !desired.contains(&key) {
                resources::remove(batch, record).await?;
            }
        }
        Ok(())
    }
}
