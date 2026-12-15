use anyhow::Context;
use mire::{Aggregate, HandledEvent, TransactionalEventHandler};
use sqlx::PgConnection;
use uuid::Uuid;

use forest_domain::triggers::{
    RESOURCE_TYPE, TriggerAggregate, TriggerEvent, TriggerPatterns, TriggerTargets,
};

use crate::repositories::org_presets;

const SET_ENABLED: &str =
    "UPDATE triggers SET enabled = $3, updated_at = now() WHERE project_id = $1 AND name = $2";

/// One `Updated` event, in one statement and one round trip, with one `updated_at`. Each column is
/// replaced as a whole set when the event carries its group — including a null pattern member and an
/// empty target array — and keeps its value when the event leaves the group out. The `$n` booleans
/// are what tell the two apart, which `COALESCE` cannot do.
const UPDATE_FROM_EVENT: &str = "UPDATE triggers SET
        branch_pattern = CASE WHEN $3 THEN $4 ELSE branch_pattern END,
        title_pattern = CASE WHEN $5 THEN $6 ELSE title_pattern END,
        author_pattern = CASE WHEN $7 THEN $8 ELSE author_pattern END,
        commit_message_pattern = CASE WHEN $9 THEN $10 ELSE commit_message_pattern END,
        source_type_pattern = CASE WHEN $11 THEN $12 ELSE source_type_pattern END,
        target_environments = CASE WHEN $13 THEN $14 ELSE target_environments END,
        target_destinations = CASE WHEN $15 THEN $16 ELSE target_destinations END,
        force_release = CASE WHEN $17 THEN $18 ELSE force_release END,
        use_pipeline = CASE WHEN $19 THEN $20 ELSE use_pipeline END,
        updated_at = now()
    WHERE project_id = $1 AND name = $2";

/// The single definition of what a trigger event means for the `triggers` row, and the mire handler
/// that runs it. A `ProjectionRunner` registers this value as it is, so an inline call and an
/// asynchronous one cannot drift apart.
///
/// Not guarded by stream version: the row carries no version column and this slice adds none, which
/// `docs/architecture/persistence.md` lists among the projections that cannot move to an
/// asynchronous runner yet.
pub struct TriggerRows;

impl TriggerRows {
    async fn apply(
        event: &TriggerEvent,
        stream_id: &str,
        conn: &mut PgConnection,
    ) -> anyhow::Result<()> {
        match event {
            TriggerEvent::Created {
                trigger_id,
                project_id,
                name,
                patterns,
                targets,
                force_release,
                use_pipeline,
            } => {
                Self::insert_created(
                    trigger_id,
                    project_id,
                    name,
                    patterns,
                    targets,
                    *force_release,
                    *use_pipeline,
                    conn,
                )
                .await
            }
            TriggerEvent::Updated {
                patterns,
                targets,
                force_release,
                use_pipeline,
            } => {
                Self::update(
                    stream_id,
                    patterns.as_ref(),
                    targets.as_ref(),
                    *force_release,
                    *use_pipeline,
                    conn,
                )
                .await
            }
            TriggerEvent::EnabledToggled { enabled } => {
                Self::set_enabled(stream_id, *enabled, conn).await
            }
            TriggerEvent::Deleted => Self::delete_row(stream_id, conn).await,
        }
    }

    /// The row a create inserted, from the parameters the command was given. `enabled` stays out of
    /// the statement, as it did before: the column defaults to `true` and only a toggle writes it.
    #[allow(clippy::too_many_arguments)]
    async fn insert_created(
        trigger_id: &Uuid,
        project_id: &Uuid,
        name: &str,
        patterns: &TriggerPatterns,
        targets: &TriggerTargets,
        force_release: bool,
        use_pipeline: bool,
        conn: &mut PgConnection,
    ) -> anyhow::Result<()> {
        sqlx::query(
            "INSERT INTO triggers (
                id, project_id, name,
                branch_pattern, title_pattern, author_pattern,
                commit_message_pattern, source_type_pattern,
                target_environments, target_destinations,
                force_release, use_pipeline
            ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)",
        )
        .bind(trigger_id)
        .bind(project_id)
        .bind(name)
        .bind(&patterns.branch)
        .bind(&patterns.title)
        .bind(&patterns.author)
        .bind(&patterns.commit_message)
        .bind(&patterns.source_type)
        .bind(&targets.environments)
        .bind(&targets.destinations)
        .bind(force_release)
        .bind(use_pipeline)
        .execute(&mut *conn)
        .await
        .context("insert trigger projection")?;
        Ok(())
    }

    /// One statement for an `Updated` event, with the columns its groups carry and no others.
    async fn update(
        stream_id: &str,
        patterns: Option<&TriggerPatterns>,
        targets: Option<&TriggerTargets>,
        force_release: Option<bool>,
        use_pipeline: Option<bool>,
        conn: &mut PgConnection,
    ) -> anyhow::Result<()> {
        let (project_id, name) = Self::stream_parts(stream_id)?;
        // One flag per column, but one decision per group: an event that carries the pattern group
        // replaces all five members, a null member clearing its column.
        let patterns_carried = patterns.is_some();
        let targets_carried = targets.is_some();

        sqlx::query(UPDATE_FROM_EVENT)
            .bind(&project_id)
            .bind(&name)
            .bind(patterns_carried)
            .bind(patterns.and_then(|p| p.branch.clone()))
            .bind(patterns_carried)
            .bind(patterns.and_then(|p| p.title.clone()))
            .bind(patterns_carried)
            .bind(patterns.and_then(|p| p.author.clone()))
            .bind(patterns_carried)
            .bind(patterns.and_then(|p| p.commit_message.clone()))
            .bind(patterns_carried)
            .bind(patterns.and_then(|p| p.source_type.clone()))
            .bind(targets_carried)
            .bind(targets.map(|t| t.environments.clone()).unwrap_or_default())
            .bind(targets_carried)
            .bind(targets.map(|t| t.destinations.clone()).unwrap_or_default())
            .bind(force_release.is_some())
            .bind(force_release.unwrap_or_default())
            .bind(use_pipeline.is_some())
            .bind(use_pipeline.unwrap_or_default())
            .execute(&mut *conn)
            .await
            .context("update trigger from its event")?;
        Ok(())
    }

    async fn set_enabled(
        stream_id: &str,
        enabled: bool,
        conn: &mut PgConnection,
    ) -> anyhow::Result<()> {
        let (project_id, name) = Self::stream_parts(stream_id)?;
        sqlx::query(SET_ENABLED)
            .bind(&project_id)
            .bind(&name)
            .bind(enabled)
            .execute(&mut *conn)
            .await
            .context("toggle trigger projection")?;
        Ok(())
    }

    async fn delete_row(stream_id: &str, conn: &mut PgConnection) -> anyhow::Result<()> {
        let (project_id, name) = Self::stream_parts(stream_id)?;
        let res = sqlx::query("DELETE FROM triggers WHERE project_id = $1 AND name = $2")
            .bind(&project_id)
            .bind(&name)
            .execute(&mut *conn)
            .await
            .context("delete trigger projection")?;

        if res.rows_affected() != 1 {
            anyhow::bail!("trigger projection not found for delete");
        }
        Ok(())
    }

    /// `trigger-<project_id>/<name>` back into its two parts. The `Updated` family carries neither,
    /// so the stream id mire hands the handler is where they come from.
    fn stream_parts(stream_id: &str) -> anyhow::Result<(Uuid, String)> {
        let id = stream_id
            .strip_prefix(TriggerAggregate::stream_category())
            .and_then(|rest| rest.strip_prefix('-'))
            .with_context(|| {
                format!(
                    "{stream_id} is not a {} stream",
                    TriggerAggregate::stream_category()
                )
            })?;
        let (project_id, name) = id
            .split_once('/')
            .with_context(|| format!("{stream_id} names no project and trigger"))?;
        Ok((
            Uuid::parse_str(project_id)
                .with_context(|| format!("{stream_id} does not name a project id"))?,
            name.to_string(),
        ))
    }
}

impl TransactionalEventHandler for TriggerRows {
    type Aggregate = TriggerAggregate;

    async fn handle(
        &self,
        event: HandledEvent<TriggerEvent>,
        conn: &mut PgConnection,
    ) -> anyhow::Result<()> {
        Self::apply(&event.event, event.stream_id(), conn).await
    }
}

pub struct TriggerCreateRows(pub Uuid);

impl TransactionalEventHandler for TriggerCreateRows {
    type Aggregate = TriggerAggregate;

    async fn handle(
        &self,
        event: HandledEvent<TriggerEvent>,
        conn: &mut PgConnection,
    ) -> anyhow::Result<()> {
        TriggerRows::apply(&event.event, event.stream_id(), conn).await?;
        if let TriggerEvent::Created {
            trigger_id,
            project_id,
            name,
            ..
        } = event.event
        {
            org_presets::record_owner(conn, self.0, project_id, RESOURCE_TYPE, &name, trigger_id)
                .await?;
        }
        Ok(())
    }
}
