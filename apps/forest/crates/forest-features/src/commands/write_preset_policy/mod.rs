use forest_domain::policies::aggregate::{
    CreatePolicyParams, PolicyCommand, RESOURCE_TYPE, UpdatePolicyConfigParams, stream_key,
};
use forest_persistence::{projections::policies::PolicyRows, repositories::org_presets};
use forest_pipeline::{CommandBatch, Outcome, handled};
use uuid::Uuid;

pub async fn create(
    batch: &mut CommandBatch<'_>,
    rule_set_id: Uuid,
    project_id: Uuid,
    name: &str,
    config: UpdatePolicyConfigParams,
    enabled: bool,
) -> anyhow::Result<()> {
    let policy_id = Uuid::now_v7();
    let command = PolicyCommand::Create {
        params: CreatePolicyParams {
            policy_id,
            project_id,
            name: name.to_owned(),
            policy_type: config.policy_type,
            config: config.config,
        },
        enabled,
    };
    record(batch, "create_policy", project_id, name, command).await?;
    org_presets::record_owner(
        batch.connection(),
        rule_set_id,
        project_id,
        RESOURCE_TYPE,
        name,
        policy_id,
    )
    .await
}

pub async fn update(
    batch: &mut CommandBatch<'_>,
    project_id: Uuid,
    name: &str,
    enabled: Option<bool>,
    config: Option<UpdatePolicyConfigParams>,
) -> anyhow::Result<()> {
    let command = PolicyCommand::Update { enabled, config };
    record(batch, "update_policy", project_id, name, command).await
}

pub async fn delete(
    batch: &mut CommandBatch<'_>,
    project_id: Uuid,
    name: &str,
) -> anyhow::Result<()> {
    record(
        batch,
        "delete_policy",
        project_id,
        name,
        PolicyCommand::Delete,
    )
    .await
}

async fn record(
    batch: &mut CommandBatch<'_>,
    command_name: &'static str,
    project_id: Uuid,
    name: &str,
    command: PolicyCommand,
) -> anyhow::Result<()> {
    let partition_key = project_id.to_string();
    let outcome = batch
        .record_in(
            command_name,
            &stream_key(&project_id, name),
            Some(&partition_key),
            |root| handled(command, root),
            PolicyRows,
        )
        .await?;
    match outcome {
        Outcome::Recorded(_) | Outcome::Unchanged(_) => Ok(()),
        Outcome::Refused(error) => Err(error),
    }
}
