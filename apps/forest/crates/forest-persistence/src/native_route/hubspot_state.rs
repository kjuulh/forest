//! Lookup-only access to the already-bound plaintext state of an approved preview.
use sqlx::PgPool;
use uuid::Uuid;

/// The exact state approved for one preview. Supply these values from trusted
/// approval, never from PR contents or from a lookup of the latest version.
#[derive(Clone, PartialEq, Eq)]
pub struct Pin {
    pub organisation_id: Uuid,
    pub project_id: Uuid,
    pub destination_id: Uuid,
    pub environment_id: Uuid,
    pub version: i64,
    /// SHA-256 of the exact UTF-8 bytes, not of normalized JSON.
    pub sha256: [u8; 32],
}

/// Confidential state for the isolated preview only, not for summaries or logs.
pub struct Snapshot {
    state_id: String,
    content: String,
}

impl Snapshot {
    pub fn state_id(&self) -> &str {
        &self.state_id
    }

    pub fn as_bytes(&self) -> &[u8] {
        self.content.as_bytes()
    }
}

/// Returns only the pre-approved head, with its bytes checked in PostgreSQL.
/// No fallback to a different locator, an older version, or an empty state.
/// Protected blobs require the existing authorized/audited state gate and
/// envelope verification; this adapter never opens them or reads their legacy fallback.
pub async fn read_snapshot(pool: &PgPool, pin: &Pin) -> Result<Option<Snapshot>, sqlx::Error> {
    Ok(snapshot(lookup(pool, pin, true, false).await?))
}

fn snapshot(row: Option<(Option<String>, Option<String>)>) -> Option<Snapshot> {
    let (state_id, content) = row?;
    Some(Snapshot {
        state_id: state_id?,
        content: content?,
    })
}

/// Recheck the same pin after execution, before using or publishing its result.
/// False means the result must be discarded. This is a point-in-time guarantee,
/// not a lease; neither call holds a state lock across execution or publication.
pub async fn is_current(pool: &PgPool, pin: &Pin) -> Result<bool, sqlx::Error> {
    Ok(lookup(pool, pin, false, false).await?.is_some())
}

/// Even a valid state binding outside the one pilot route is not a PR input.
pub async fn read_pilot_snapshot(
    pool: &PgPool,
    pin: &Pin,
) -> Result<Option<Snapshot>, sqlx::Error> {
    Ok(snapshot(lookup(pool, pin, true, true).await?))
}

pub async fn is_pilot_current(pool: &PgPool, pin: &Pin) -> Result<bool, sqlx::Error> {
    Ok(lookup(pool, pin, false, true).await?.is_some())
}

/// Read the latest exact state head for the one pilot route and return both
/// the snapshot and the pin it was observed at. This is not a lock: callers
/// recheck `is_pilot_current` after execution before publishing anything.
pub struct CurrentSnapshot {
    pub pin: Pin,
    pub snapshot: Snapshot,
}

pub async fn read_current_pilot_snapshot(
    pool: &PgPool,
    project_id: Uuid,
    destination_id: Uuid,
) -> Result<Option<CurrentSnapshot>, sqlx::Error> {
    let row: Option<(Uuid, Uuid, Uuid, Uuid, i64, Vec<u8>, String)> = sqlx::query_as(
        "WITH owner AS MATERIALIZED (
            SELECT o.id AS organisation_id, p.id AS project_id, d.id AS destination_id,
                   e.id AS environment_id, b.state_id
            FROM projects p
            JOIN organisations o ON o.name = p.organisation
            JOIN destinations d ON d.organisation = o.name AND d.id = $2
            JOIN environments e ON e.organisation = o.name AND e.id = d.environment_id
              AND e.name = d.environment
            JOIN terraform_state_bindings b ON b.state_id = e.name || '.' || p.id::text
              AND b.organisation = o.name AND b.destination = d.name
              AND b.bound_at >= GREATEST(o.created_at, p.created, d.created, e.created_at)
            WHERE p.id = $1
              AND o.name = 'understory' AND p.project = 'infrastructure-hubspot'
              AND d.name = 'hubspot' AND e.name = 'hubspot'
              AND d.type_organisation = 'forest' AND d.type_name = 'terraform' AND d.type_version = 1
              AND (NOT (d.metadata ? 'forest_release_project_id')
                   OR d.metadata->>'forest_release_project_id' = p.id::text)
              AND NOT EXISTS (
                SELECT 1 FROM terraform_protected_scopes s
                WHERE s.project_id = p.id AND s.destination_id = d.id
              )
         ), fenced AS MATERIALIZED (
            SELECT owner.* FROM owner WHERE terraform_legacy_locator_available(owner.state_id)
         )
         SELECT fenced.organisation_id, fenced.project_id, fenced.destination_id,
                fenced.environment_id, head.id,
                sha256(convert_to(head.content, 'UTF8')), head.content
         FROM fenced
         CROSS JOIN LATERAL (
            SELECT id, content FROM terraform_states WHERE state_id = fenced.state_id
            ORDER BY id DESC LIMIT 1
         ) head
         WHERE octet_length(head.content) BETWEEN 1 AND 16777216",
    )
    .bind(project_id)
    .bind(destination_id)
    .fetch_optional(pool)
    .await?;
    let Some((organisation_id, project_id, destination_id, environment_id, version, sha, content)) =
        row
    else {
        return Ok(None);
    };
    let sha256: [u8; 32] = sha
        .try_into()
        .map_err(|_| sqlx::Error::Protocol("invalid state digest length".into()))?;
    Ok(Some(CurrentSnapshot {
        pin: Pin {
            organisation_id,
            project_id,
            destination_id,
            environment_id,
            version,
            sha256,
        },
        snapshot: Snapshot {
            state_id: format!("hubspot.{project_id}"),
            content,
        },
    }))
}

async fn lookup(
    pool: &PgPool,
    pin: &Pin,
    read_body: bool,
    pilot_only: bool,
) -> Result<Option<(Option<String>, Option<String>)>, sqlx::Error> {
    if pin.version <= 0 {
        return Ok(None);
    }

    // Match the native route's environment registry join and the existing owner
    // binding for the legacy locator. A name-only binding cannot prove ownership
    // for a registry entry created after it. The release-project override may
    // restrict ownership, but it does not substitute for a persisted binding.
    // Use the ordinary shared enrollment fence in this short statement only;
    // it serializes against protected enrollment even if it has to wait on
    // a concurrent insert. No durable lock row is accessed or created.
    sqlx::query_as(
        "WITH owner AS MATERIALIZED (
            SELECT b.state_id
            FROM organisations o
            JOIN projects p ON p.organisation = o.name AND p.id = $2
            JOIN destinations d ON d.organisation = o.name AND d.id = $3
            JOIN environments e ON e.organisation = o.name AND e.id = d.environment_id
              AND e.name = d.environment AND e.id = $4
            JOIN terraform_state_bindings b ON b.state_id = e.name || '.' || p.id::text
              AND b.organisation = o.name AND b.destination = d.name
              AND b.bound_at >= GREATEST(o.created_at, p.created, d.created, e.created_at)
            WHERE o.id = $1
              AND (NOT $8 OR (o.name = 'understory' AND p.project = 'infrastructure-hubspot'
                              AND d.name = 'hubspot' AND e.name = 'hubspot'))
              AND d.type_organisation = 'forest' AND d.type_name = 'terraform' AND d.type_version = 1
              AND (NOT (d.metadata ? 'forest_release_project_id')
                   OR d.metadata->>'forest_release_project_id' = p.id::text)
              AND NOT EXISTS (
                SELECT 1 FROM terraform_protected_scopes s
                WHERE s.project_id = p.id AND s.destination_id = d.id
              )
         ), fenced AS MATERIALIZED (
            SELECT state_id FROM owner WHERE terraform_legacy_locator_available(state_id)
         )
         SELECT CASE WHEN $7 THEN fenced.state_id END, CASE WHEN $7 THEN head.content END
         FROM fenced
         CROSS JOIN LATERAL (
            SELECT id, content FROM terraform_states WHERE state_id = fenced.state_id
            ORDER BY id DESC LIMIT 1
         ) head
         WHERE head.id = $5 AND sha256(convert_to(head.content, 'UTF8')) = $6
           AND (NOT $8 OR octet_length(head.content) BETWEEN 1 AND 16777216)",
    )
    .bind(pin.organisation_id)
    .bind(pin.project_id)
    .bind(pin.destination_id)
    .bind(pin.environment_id)
    .bind(pin.version)
    .bind(pin.sha256.as_slice())
    .bind(read_body)
    .bind(pilot_only)
    .fetch_optional(pool)
    .await
}

#[cfg(test)]
mod tests;

#[cfg(feature = "testing")]
pub mod fixtures;
