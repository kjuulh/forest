use anyhow::Context;
use mire::{Aggregate, HandledEvent, TransactionalEventHandler};
use sqlx::PgConnection;

use forest_domain::policies::script::{PolicyScript, PolicyScriptEvent};

/// The single definition of what a policy-script event means for the `policy_scripts` and
/// `policy_script_versions` read models, and the mire handler that runs it. A `ProjectionRunner`
/// registers this value as it is, so an inline call and an asynchronous one cannot drift apart.
pub struct PolicyScriptRows;

impl PolicyScriptRows {
    /// Guarded by stream version, so a replayed or older event never moves a row backwards.
    async fn apply(
        event: &PolicyScriptEvent,
        stream_id: &str,
        stream_version: i64,
        conn: &mut PgConnection,
    ) -> anyhow::Result<()> {
        let (organisation, name) = Self::stream_parts(stream_id)?;
        match event {
            PolicyScriptEvent::Published {
                version,
                hash,
                script,
                published_by,
                at,
                ..
            } => {
                let version = *version as i32;
                sqlx::query!(
                    r#"INSERT INTO policy_script_versions
                       (organisation, name, version, hash, script, published_at, published_by,
                        stream_version)
                   VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
                   ON CONFLICT (organisation, name, version) DO NOTHING"#,
                    organisation,
                    name,
                    version,
                    hash,
                    script,
                    at,
                    published_by,
                    stream_version,
                )
                .execute(&mut *conn)
                .await
                .context("project policy script version")?;
                sqlx::query!(
                    r#"INSERT INTO policy_scripts
                       (organisation, name, version, hash, status, published_at, published_by,
                        stream_version)
                   VALUES ($1, $2, $3, $4, 'active', $5, $6, $7)
                   ON CONFLICT (organisation, name) DO UPDATE SET
                       version = EXCLUDED.version, hash = EXCLUDED.hash, status = 'active',
                       published_at = EXCLUDED.published_at,
                       published_by = EXCLUDED.published_by,
                       retired_at = NULL, retired_by = NULL,
                       stream_version = EXCLUDED.stream_version
                   WHERE policy_scripts.stream_version < EXCLUDED.stream_version"#,
                    organisation,
                    name,
                    version,
                    hash,
                    at,
                    published_by,
                    stream_version,
                )
                .execute(conn)
                .await
                .context("project policy script")?;
            }
            PolicyScriptEvent::Retired { retired_by, at, .. } => {
                sqlx::query!(
                    r#"UPDATE policy_scripts
                   SET status = 'retired', retired_at = $3, retired_by = $4, stream_version = $5
                   WHERE organisation = $1 AND name = $2 AND stream_version < $5"#,
                    organisation,
                    name,
                    at,
                    retired_by,
                    stream_version,
                )
                .execute(conn)
                .await
                .context("project policy script retirement")?;
            }
        }
        Ok(())
    }

    /// `forest-policy-script-<organisation>/<name>` back to its two parts. Organisation and policy
    /// names both exclude '/', so the id is injective and the first '/' separates them.
    fn stream_parts(stream_id: &str) -> anyhow::Result<(&str, &str)> {
        let id = stream_id
            .strip_prefix(PolicyScript::stream_category())
            .and_then(|rest| rest.strip_prefix('-'))
            .with_context(|| {
                format!(
                    "{stream_id} is not a {} stream",
                    PolicyScript::stream_category()
                )
            })?;
        id.split_once('/')
            .with_context(|| format!("{stream_id} names no organisation and policy"))
    }
}

impl TransactionalEventHandler for PolicyScriptRows {
    type Aggregate = PolicyScript;

    async fn handle(
        &self,
        event: HandledEvent<PolicyScriptEvent>,
        conn: &mut PgConnection,
    ) -> anyhow::Result<()> {
        Self::apply(
            &event.event,
            event.stream_id(),
            event.stream_version(),
            conn,
        )
        .await
    }
}
