use sqlx::PgPool;

use super::{VisibilityReadError, VisibilityRecord};

pub(super) async fn set(
    db: &PgPool,
    organisation: &str,
    visibility: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE organisations SET visibility = $2, updated_at = now() WHERE name = $1")
        .bind(organisation)
        .bind(visibility)
        .execute(db)
        .await?;
    Ok(())
}

pub(super) async fn get(
    db: &PgPool,
    organisation: &str,
    project: Option<&str>,
) -> Result<VisibilityRecord, VisibilityReadError> {
    let organisation_visibility =
        sqlx::query_scalar("SELECT visibility FROM organisations WHERE name = $1")
            .bind(organisation)
            .fetch_one(db)
            .await
            .map_err(VisibilityReadError::Organisation)?;

    let project_visibility = match project {
        Some(project) => Some(
            sqlx::query_scalar::<_, String>(
                "SELECT visibility FROM projects WHERE organisation = $1 AND project = $2",
            )
            .bind(organisation)
            .bind(project)
            .fetch_optional(db)
            .await
            .map_err(VisibilityReadError::Project)?
            .ok_or(VisibilityReadError::ProjectNotFound)?,
        ),
        None => None,
    };
    Ok(VisibilityRecord {
        organisation: organisation_visibility,
        project: project_visibility,
    })
}
