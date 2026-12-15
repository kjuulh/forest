use anyhow::{Context, bail};
use forest_domain::{
    org_presets::rules::{
        OrgRuleSetRecord, RESOURCE_POLICY, RESOURCE_RELEASE_PIPELINE, RESOURCE_TRIGGER,
        StoredOrgPolicyRule, StoredOrgReleasePipelineRule, StoredOrgTriggerRule,
    },
    policies::aggregate::UpdatePolicyConfigParams,
};
use forest_persistence::repositories::{
    org_presets::{self, Materialization, Resource},
    release_pipelines,
};
use forest_pipeline::CommandBatch;
use uuid::Uuid;

use crate::{CreateTrigger, DeleteTrigger, UpdateTrigger, commands::write_preset_policy};

pub(super) async fn apply(
    batch: &mut CommandBatch<'_>,
    rule: &OrgRuleSetRecord,
    project: Uuid,
) -> anyhow::Result<()> {
    for policy in &rule.policies {
        materialize_policy(batch, rule.id, project, policy)
            .await
            .with_context(|| format!("materialize policy '{}'", policy.name))?;
    }
    for trigger in &rule.triggers {
        materialize_trigger(batch, rule.id, project, trigger)
            .await
            .with_context(|| format!("materialize trigger '{}'", trigger.name))?;
    }
    for pipeline in &rule.release_pipelines {
        materialize_pipeline(batch, rule.id, project, pipeline)
            .await
            .with_context(|| format!("materialize release pipeline '{}'", pipeline.name))?;
    }
    Ok(())
}

async fn materialize_policy(
    batch: &mut CommandBatch<'_>,
    set: Uuid,
    project: Uuid,
    rule: &StoredOrgPolicyRule,
) -> anyhow::Result<()> {
    let action = org_presets::resource(
        batch.connection(),
        set,
        project,
        RESOURCE_POLICY,
        &rule.name,
    )
    .await?;
    if matches!(action, Resource::Override) {
        return Ok(());
    }
    let config = UpdatePolicyConfigParams {
        policy_type: rule.policy_type.clone(),
        config: rule.config.clone(),
    };
    match action {
        Resource::Owned => {
            write_preset_policy::update(
                batch,
                project,
                &rule.name,
                Some(rule.enabled),
                Some(config),
            )
            .await
        }
        Resource::Missing => {
            write_preset_policy::create(batch, set, project, &rule.name, config, rule.enabled).await
        }
        Resource::Override => Ok(()),
    }
}

async fn materialize_trigger(
    batch: &mut CommandBatch<'_>,
    set: Uuid,
    project: Uuid,
    rule: &StoredOrgTriggerRule,
) -> anyhow::Result<()> {
    match org_presets::resource(
        batch.connection(),
        set,
        project,
        RESOURCE_TRIGGER,
        &rule.name,
    )
    .await?
    {
        Resource::Owned => {
            UpdateTrigger::handle_in_batch(
                batch,
                project,
                &rule.name,
                Some(rule.enabled),
                Some(rule.patterns()),
                Some(rule.targets()),
                Some(rule.force_release),
                Some(rule.use_pipeline),
            )
            .await?
        }
        Resource::Missing => {
            CreateTrigger::handle_in_batch(
                batch,
                set,
                project,
                rule.name.clone(),
                rule.patterns(),
                rule.targets(),
                rule.force_release,
                rule.use_pipeline,
            )
            .await?;
            if !rule.enabled {
                UpdateTrigger::handle_in_batch(
                    batch,
                    project,
                    &rule.name,
                    Some(false),
                    None,
                    None,
                    None,
                    None,
                )
                .await?;
            }
        }
        Resource::Override => {}
    }
    Ok(())
}

async fn materialize_pipeline(
    batch: &mut CommandBatch<'_>,
    set: Uuid,
    project: Uuid,
    rule: &StoredOrgReleasePipelineRule,
) -> anyhow::Result<()> {
    let conn = batch.connection();
    match org_presets::resource(conn, set, project, RESOURCE_RELEASE_PIPELINE, &rule.name).await? {
        Resource::Owned => {
            let stages = serde_json::to_value(&rule.stages)?;
            release_pipelines::update(conn, &project, &rule.name, Some(rule.enabled), Some(stages))
                .await?;
        }
        Resource::Missing => {
            let stages = serde_json::to_value(&rule.stages)?;
            let record =
                release_pipelines::create(&mut *conn, project, rule.name.clone(), stages).await?;
            org_presets::record_owner(
                conn,
                set,
                project,
                RESOURCE_RELEASE_PIPELINE,
                &rule.name,
                record.id,
            )
            .await?;
            if !rule.enabled {
                release_pipelines::update(conn, &project, &rule.name, Some(false), None).await?;
            }
        }
        Resource::Override => {}
    }
    Ok(())
}

pub(super) async fn remove(
    batch: &mut CommandBatch<'_>,
    row: Materialization,
) -> anyhow::Result<()> {
    if org_presets::resource_id(
        batch.connection(),
        row.project_id,
        &row.resource_type,
        &row.resource_name,
    )
    .await?
        == Some(row.resource_id)
    {
        match row.resource_type.as_str() {
            RESOURCE_POLICY => {
                write_preset_policy::delete(batch, row.project_id, &row.resource_name).await?
            }
            RESOURCE_TRIGGER => {
                DeleteTrigger::handle_in_batch(batch, row.project_id, &row.resource_name).await?
            }
            RESOURCE_RELEASE_PIPELINE => {
                release_pipelines::delete(batch.connection(), &row.project_id, &row.resource_name)
                    .await?
            }
            other => bail!("unknown materialized resource type: {other}"),
        }
    }
    org_presets::forget(batch.connection(), row.id).await
}
