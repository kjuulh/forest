use anyhow::{Context, bail};
use forest_domain::org_presets::rules::{
    OrgRuleSetInput, OrgRuleSetRecord, RESOURCE_POLICY, RESOURCE_RELEASE_PIPELINE, RESOURCE_TRIGGER,
};
use serde_json::Value;
use sqlx::{PgConnection, PgExecutor, PgPool, Row, postgres::PgRow};
use uuid::Uuid;

#[derive(Clone)]
pub struct OrgRuleSetsStore(PgPool);

impl OrgRuleSetsStore {
    pub fn new(db: PgPool) -> Self {
        Self(db)
    }

    pub async fn create(&self, input: OrgRuleSetInput) -> anyhow::Result<OrgRuleSetRecord> {
        create(&self.0, input).await
    }

    pub async fn update(&self, input: OrgRuleSetInput) -> anyhow::Result<OrgRuleSetRecord> {
        update(&self.0, input).await
    }

    pub async fn list(&self, organisation: &str) -> anyhow::Result<Vec<OrgRuleSetRecord>> {
        list(&self.0, organisation).await
    }

    pub async fn detach(&self, kind: &str, resource_id: Uuid) -> anyhow::Result<()> {
        detach(&self.0, kind, resource_id).await
    }
}

#[derive(sqlx::FromRow)]
pub struct PresetProject {
    pub id: Uuid,
    pub project: String,
    pub metadata: Value,
}

pub async fn project_for_update(
    conn: &mut PgConnection,
    organisation: &str,
    project: &str,
) -> anyhow::Result<Option<PresetProject>> {
    sqlx::query_as("SELECT id, project, metadata FROM projects WHERE organisation = $1 AND project = $2 FOR UPDATE")
        .bind(organisation).bind(project).fetch_optional(conn).await
        .context("load project for organisation rule set")
}

pub async fn projects_for_update(
    conn: &mut PgConnection,
    organisation: &str,
) -> anyhow::Result<Vec<PresetProject>> {
    sqlx::query_as("SELECT id, project, metadata FROM projects WHERE organisation = $1 ORDER BY project FOR UPDATE")
        .bind(organisation).fetch_all(conn).await
        .context("load projects for organisation rule set")
}

async fn create(db: &PgPool, input: OrgRuleSetInput) -> anyhow::Result<OrgRuleSetRecord> {
    let row = sqlx::query(
        "INSERT INTO organisation_rule_sets (organisation, name, enabled, selector, policies, triggers, release_pipelines)
         VALUES ($1, $2, $3, $4, $5, $6, $7)
         RETURNING id, organisation, name, enabled, selector, policies, triggers, release_pipelines, created_at, updated_at",
    )
    .bind(input.organisation).bind(input.name).bind(input.enabled)
    .bind(serde_json::to_value(input.selector).context("serialize selector")?)
    .bind(serde_json::to_value(input.policies).context("serialize policies")?)
    .bind(serde_json::to_value(input.triggers).context("serialize triggers")?)
    .bind(serde_json::to_value(input.release_pipelines).context("serialize release pipelines")?)
    .fetch_one(db).await.context("create organisation rule set")?;
    rule_set(row)
}

async fn update(db: &PgPool, input: OrgRuleSetInput) -> anyhow::Result<OrgRuleSetRecord> {
    let row = sqlx::query(
        "UPDATE organisation_rule_sets SET enabled = $3, selector = $4, policies = $5,
            triggers = $6, release_pipelines = $7, updated_at = now()
         WHERE organisation = $1 AND name = $2
         RETURNING id, organisation, name, enabled, selector, policies, triggers, release_pipelines, created_at, updated_at",
    )
    .bind(input.organisation).bind(input.name).bind(input.enabled)
    .bind(serde_json::to_value(input.selector).context("serialize selector")?)
    .bind(serde_json::to_value(input.policies).context("serialize policies")?)
    .bind(serde_json::to_value(input.triggers).context("serialize triggers")?)
    .bind(serde_json::to_value(input.release_pipelines).context("serialize release pipelines")?)
    .fetch_optional(db).await.context("update organisation rule set")?
    .context("organisation rule set not found")?;
    rule_set(row)
}

pub async fn list<'e>(
    db: impl PgExecutor<'e>,
    organisation: &str,
) -> anyhow::Result<Vec<OrgRuleSetRecord>> {
    sqlx::query(
        "SELECT id, organisation, name, enabled, selector, policies, triggers,
                       release_pipelines, created_at, updated_at
                FROM organisation_rule_sets WHERE organisation = $1 ORDER BY name FOR SHARE",
    )
    .bind(organisation)
    .fetch_all(db)
    .await
    .context("list organisation rule sets")?
    .into_iter()
    .map(rule_set)
    .collect()
}

pub async fn get<'e>(
    db: impl PgExecutor<'e>,
    id: Uuid,
) -> anyhow::Result<Option<OrgRuleSetRecord>> {
    sqlx::query(
        "SELECT id, organisation, name, enabled, selector, policies, triggers,
                       release_pipelines, created_at, updated_at
                FROM organisation_rule_sets WHERE id = $1 FOR SHARE",
    )
    .bind(id)
    .fetch_optional(db)
    .await
    .context("get organisation rule set by id")?
    .map(rule_set)
    .transpose()
}

pub async fn delete(
    conn: &mut PgConnection,
    organisation: &str,
    name: &str,
) -> anyhow::Result<Uuid> {
    sqlx::query_scalar(
        "DELETE FROM organisation_rule_sets WHERE organisation = $1 AND name = $2 RETURNING id",
    )
    .bind(organisation)
    .bind(name)
    .fetch_optional(conn)
    .await
    .context("delete organisation rule set")?
    .context("organisation rule set not found")
}

pub async fn id(conn: &mut PgConnection, organisation: &str, name: &str) -> anyhow::Result<Uuid> {
    sqlx::query_scalar(
        "SELECT id FROM organisation_rule_sets WHERE organisation = $1 AND name = $2 FOR UPDATE",
    )
    .bind(organisation)
    .bind(name)
    .fetch_optional(conn)
    .await
    .context("get organisation rule set")?
    .context("organisation rule set not found")
}

fn rule_set(row: PgRow) -> anyhow::Result<OrgRuleSetRecord> {
    Ok(OrgRuleSetRecord {
        id: row.try_get("id").context("read id")?,
        organisation: row.try_get("organisation").context("read organisation")?,
        name: row.try_get("name").context("read name")?,
        enabled: row.try_get("enabled").context("read enabled")?,
        selector: serde_json::from_value(row.try_get("selector").context("read selector")?)
            .context("parse selector")?,
        policies: serde_json::from_value(row.try_get("policies").context("read policies")?)
            .context("parse policies")?,
        triggers: serde_json::from_value(row.try_get("triggers").context("read triggers")?)
            .context("parse triggers")?,
        release_pipelines: serde_json::from_value(
            row.try_get("release_pipelines")
                .context("read release pipelines")?,
        )
        .context("parse release pipelines")?,
        created_at: row.try_get("created_at").context("read created_at")?,
        updated_at: row.try_get("updated_at").context("read updated_at")?,
    })
}

#[derive(sqlx::FromRow)]
pub struct Materialization {
    pub id: Uuid,
    pub project_id: Uuid,
    pub resource_type: String,
    pub resource_name: String,
    pub resource_id: Uuid,
}

pub async fn materializations(
    conn: &mut PgConnection,
    rule_set_id: Uuid,
    project_id: Uuid,
) -> anyhow::Result<Vec<Materialization>> {
    sqlx::query_as("SELECT id, project_id, resource_type, resource_name, resource_id
                    FROM organisation_rule_set_materializations WHERE rule_set_id = $1 AND project_id = $2")
        .bind(rule_set_id).bind(project_id).fetch_all(conn).await.context("load project materializations")
}

pub async fn forget(conn: &mut PgConnection, id: Uuid) -> anyhow::Result<()> {
    sqlx::query("DELETE FROM organisation_rule_set_materializations WHERE id = $1")
        .bind(id)
        .execute(conn)
        .await
        .context("delete organisation rule materialization")?;
    Ok(())
}

async fn detach(db: &PgPool, kind: &str, resource_id: Uuid) -> anyhow::Result<()> {
    sqlx::query("DELETE FROM organisation_rule_set_materializations WHERE resource_type = $1 AND resource_id = $2")
        .bind(kind).bind(resource_id).execute(db).await.with_context(|| format!("detach {kind} from its rule set"))?;
    Ok(())
}

pub enum Resource {
    Owned,
    Override,
    Missing,
}

pub async fn resource(
    conn: &mut PgConnection,
    rule_set_id: Uuid,
    project_id: Uuid,
    kind: &str,
    name: &str,
) -> anyhow::Result<Resource> {
    let existing = resource_id(conn, project_id, kind, name).await?;
    let ownership: Option<(Uuid, Uuid)> = sqlx::query_as(
        "SELECT id, resource_id FROM organisation_rule_set_materializations
         WHERE rule_set_id = $1 AND project_id = $2 AND resource_type = $3 AND resource_name = $4",
    )
    .bind(rule_set_id)
    .bind(project_id)
    .bind(kind)
    .bind(name)
    .fetch_optional(&mut *conn)
    .await
    .context("find organisation rule materialization")?;
    if let Some((id, owned)) = ownership {
        if existing == Some(owned) {
            return Ok(Resource::Owned);
        }
        forget(conn, id).await?;
    }
    Ok(if existing.is_some() {
        Resource::Override
    } else {
        Resource::Missing
    })
}

pub async fn resource_id(
    conn: &mut PgConnection,
    project_id: Uuid,
    kind: &str,
    name: &str,
) -> anyhow::Result<Option<Uuid>> {
    let query = match kind {
        RESOURCE_POLICY => "SELECT id FROM policies WHERE project_id = $1 AND name = $2",
        RESOURCE_TRIGGER => "SELECT id FROM triggers WHERE project_id = $1 AND name = $2",
        RESOURCE_RELEASE_PIPELINE => {
            "SELECT id FROM release_pipelines WHERE project_id = $1 AND name = $2"
        }
        other => bail!("unknown resource type: {other}"),
    };
    sqlx::query_scalar(query)
        .bind(project_id)
        .bind(name)
        .fetch_optional(conn)
        .await
        .with_context(|| format!("check existing {kind} resource"))
}

pub async fn record_owner(
    conn: &mut PgConnection,
    rule_set_id: Uuid,
    project_id: Uuid,
    resource_type: &str,
    resource_name: &str,
    resource_id: Uuid,
) -> anyhow::Result<()> {
    sqlx::query(
        "INSERT INTO organisation_rule_set_materializations (
             rule_set_id, project_id, resource_type, resource_name, resource_id
         ) VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(rule_set_id)
    .bind(project_id)
    .bind(resource_type)
    .bind(resource_name)
    .bind(resource_id)
    .execute(conn)
    .await
    .context("upsert organisation rule materialization")?;
    Ok(())
}
