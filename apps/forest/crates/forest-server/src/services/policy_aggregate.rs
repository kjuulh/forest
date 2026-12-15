use anyhow::Context;
use forest_domain::policies::aggregate::{
    CreatePolicyParams, PolicyAggregate, PolicyCommand, UpdatePolicyConfigParams, stream_key,
};
use forest_persistence::projections::policies::PolicyRows;
use forest_pipeline::{CommandPipeline, Outcome, handled};
use mire::EventStore;
use sqlx::PgPool;
use uuid::Uuid;

use crate::services::policy::PolicyRecord;

#[derive(Clone)]
pub struct PolicyAggregateService {
    pipeline: CommandPipeline,
    db: PgPool,
}

impl PolicyAggregateService {
    pub fn new(event_store: EventStore, db: PgPool) -> Self {
        Self {
            pipeline: CommandPipeline::new(event_store),
            db,
        }
    }

    pub async fn create(
        &self,
        project_id: Uuid,
        name: String,
        policy_type: String,
        config: serde_json::Value,
    ) -> anyhow::Result<PolicyRecord> {
        let key = stream_key(&project_id, &name);
        let command = PolicyCommand::Create {
            params: CreatePolicyParams {
                policy_id: Uuid::now_v7(),
                project_id,
                name,
                policy_type,
                config,
            },
            enabled: true,
        };
        let state = match self
            .record("create_policy", &project_id, &key, command)
            .await?
        {
            Outcome::Recorded(state) | Outcome::Unchanged(state) => state,
            Outcome::Refused(error) => return Err(error),
        };
        self.get_by_name(&project_id, &state.name)
            .await?
            .context("policy projection not found after create")
    }

    pub async fn update(
        &self,
        project_id: &Uuid,
        name: &str,
        enabled: Option<bool>,
        config: Option<(String, serde_json::Value)>,
    ) -> anyhow::Result<PolicyRecord> {
        let command = PolicyCommand::Update {
            enabled,
            config: config.map(|(policy_type, config)| UpdatePolicyConfigParams {
                policy_type,
                config,
            }),
        };
        let key = stream_key(project_id, name);
        let missing = match self
            .record("update_policy", project_id, &key, command)
            .await?
        {
            Outcome::Recorded(_) => "policy not found after update",
            Outcome::Unchanged(_) => "policy not found",
            Outcome::Refused(error) => return Err(error),
        };
        self.get_by_name(project_id, name).await?.context(missing)
    }

    pub async fn delete(&self, project_id: &Uuid, name: &str) -> anyhow::Result<()> {
        let key = stream_key(project_id, name);
        match self
            .record("delete_policy", project_id, &key, PolicyCommand::Delete)
            .await?
        {
            Outcome::Recorded(_) | Outcome::Unchanged(_) => Ok(()),
            Outcome::Refused(error) => Err(error),
        }
    }

    async fn record(
        &self,
        label: &'static str,
        project_id: &Uuid,
        key: &str,
        command: PolicyCommand,
    ) -> anyhow::Result<Outcome<PolicyAggregate, anyhow::Error>> {
        let partition_key = project_id.to_string();
        Ok(self
            .pipeline
            .record_in(
                label,
                key,
                Some(&partition_key),
                |root| handled(command, root),
                PolicyRows,
            )
            .await?)
    }

    async fn get_by_name(
        &self,
        project_id: &Uuid,
        name: &str,
    ) -> anyhow::Result<Option<PolicyRecord>> {
        let rec = sqlx::query_as!(
            PolicyRecord,
            r#"SELECT id, project_id, name, enabled, policy_type, config, created_at, updated_at
            FROM policies
            WHERE project_id = $1 AND name = $2"#,
            project_id,
            name,
        )
        .fetch_optional(&self.db)
        .await
        .context("get policy by name")?;

        Ok(rec)
    }
}

pub trait PolicyAggregateServiceState {
    fn policy_aggregate_service(&self) -> PolicyAggregateService;
}

impl PolicyAggregateServiceState for crate::state::State {
    fn policy_aggregate_service(&self) -> PolicyAggregateService {
        PolicyAggregateService::new(self.event_store.clone(), self.db.clone())
    }
}
