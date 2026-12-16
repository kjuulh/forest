//! Read current identities rather than inferring the environment from a destination name.
use serde_json::Value;
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

pub mod hubspot_state;

/// Call after locking the queued release. Hold the destination through commit
/// so an ownership edit cannot land between validation and assignment.
pub async fn can_assign(
    conn: &mut PgConnection,
    destination: Uuid,
    project: Uuid,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT true FROM destinations
         WHERE id = $1 AND (NOT (metadata ? 'forest_release_project_id')
                             OR metadata->>'forest_release_project_id' = $2::uuid::text)
         FOR SHARE",
    )
    .bind(destination)
    .bind(project)
    .fetch_optional(conn)
    .await
    .map(|row| row.unwrap_or(false))
}

/// A scheduler refusal must not fail work already claimed by another replica.
pub async fn lock_queued(conn: &mut PgConnection, release: Uuid) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT true FROM release_states WHERE release_id = $1 AND status = 'QUEUED' FOR UPDATE",
    )
    .bind(release)
    .fetch_optional(conn)
    .await
    .map(|row| row.unwrap_or(false))
}

#[derive(sqlx::FromRow)]
pub struct Authority {
    pub organisation: String,
    pub project: String,
    pub environment_id: Uuid,
    pub environment: String,
    pub destination: String,
    pub metadata: Value,
    pub pipeline_id: Uuid,
    pub reference: Value,
    pub items: Option<Value>,
    pub stages: Value,
    pub fingerprint: String,
}

/// The selected enabled pipeline must be the only one targeting this environment.
/// A second annotation for the artifact also invalidates the operator's attestation.
pub async fn authority(
    conn: &mut PgConnection,
    project: Uuid,
    destination: Uuid,
    artifact: Uuid,
    annotation: Uuid,
) -> Result<Option<Authority>, sqlx::Error> {
    // Pin the raw JSONB, not only the fields retained by typed deserialization.
    // No destination inputs or annotation data need to go in the frozen intent.
    sqlx::query_as(
        "SELECT p.organisation, p.project, e.id AS environment_id, e.name AS environment,
                d.name AS destination, d.metadata, rp.id AS pipeline_id,
                a.ref AS reference, a.deployment_items AS items, rp.stages,
                encode(sha256(convert_to(jsonb_build_array(
                    p.id,p.organisation,p.project,e.id,e.name,d.id,d.name,d.metadata,
                    rp.id,rp.stages,a.id,a.artifact_id,a.ref,a.deployment_items
                )::text, 'UTF8')), 'hex') AS fingerprint
         FROM projects p
         JOIN annotations a ON a.project_id = p.id AND a.id = $1 AND a.artifact_id = $2
         JOIN destinations d ON d.organisation = p.organisation AND d.id = $3
         JOIN environments e ON e.organisation = p.organisation AND e.id = d.environment_id
           AND e.name = d.environment
         JOIN release_pipelines rp ON rp.project_id = p.id AND rp.name = d.name AND rp.enabled
         WHERE p.id = $4
           AND d.type_organisation = 'forest' AND d.type_name = 'terraform' AND d.type_version = 1
           AND (NOT (d.metadata ? 'forest_release_project_id')
                OR d.metadata->>'forest_release_project_id' = p.id::text)
           AND NOT EXISTS (SELECT 1 FROM annotations other WHERE other.artifact_id = $2 AND other.id <> a.id)
           AND NOT EXISTS (
               SELECT 1 FROM release_pipelines other CROSS JOIN LATERAL jsonb_each(other.stages) node
               WHERE other.project_id = p.id AND other.enabled AND other.id <> rp.id
                 AND node.value->>'environment' = e.name
           )
         FOR SHARE OF p,a,d,e,rp"
    )
    .bind(annotation).bind(artifact).bind(destination).bind(project)
    .fetch_optional(conn).await
}

/// A concurrent insert can win the per-artifact upsert. Check its actual scope in the same transaction.
pub async fn same_intent(
    db: &mut PgConnection,
    intent: Uuid,
    annotation: Uuid,
    project: Uuid,
    stages: &Value,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT annotation_id = $2 AND project_id = $3 AND stages = $4
         FROM release_intents WHERE id = $1",
    )
    .bind(intent)
    .bind(annotation)
    .bind(project)
    .bind(stages)
    .fetch_one(db)
    .await
}

/// Public artifact IDs can alias a staging upload. Only the intake executor may
/// consume that upload once an intake has been admitted, regardless of its status.
/// Only ordinary work supplies a project. Return the organisation to check
/// for copies, if it has any intakes. Never infer it from another annotation
/// of the same upload, or hash ordinary files because a different tenant enrolled.
pub async fn require_unconsumed<'a>(
    db: impl sqlx::Executor<'a, Database = sqlx::Postgres>,
    upload: Uuid,
    project: Option<Uuid>,
) -> anyhow::Result<Option<String>> {
    let (used, scope): (bool, Option<String>) = sqlx::query_as(
        "SELECT EXISTS (
            SELECT FROM artifacts a JOIN release_intents i ON i.artifact = a.id
            WHERE a.artifact_id = $1 AND (jsonb_path_exists(i.stages, '$.*.native_intake')
                    OR jsonb_path_exists(i.stages, '$.*.native_proposal'))
         ), CASE WHEN EXISTS (
            SELECT FROM projects p JOIN release_intents i ON i.project_id = p.id
            WHERE p.organisation = owner.organisation
              AND jsonb_path_exists(i.stages, '$.*.native_intake')
         ) THEN owner.organisation END
         FROM (
            SELECT NULL::text AS organisation WHERE $2::uuid IS NULL
            UNION ALL
            SELECT organisation FROM projects WHERE id = $2
         ) owner",
    )
    .bind(upload)
    .bind(project)
    .fetch_one(db)
    .await?;
    if used {
        return Err(forest_domain::native_route::Refused("already consumed intake upload").into());
    }
    Ok(scope)
}

/// A complete set of approved file contents remains a copy even if repackaged
/// with different paths, selectors or extra files in the same organisation.
/// Never compare across organisations or scan historical blobs. At admission use the
/// staged DB contents; at execution check the actual bytes read from storage.
/// This is not a similarity test: edited roots are fenced by target identity.
pub async fn reject_intake_copy<'a>(
    db: impl sqlx::Executor<'a, Database = sqlx::Postgres>,
    organisation: &str,
    upload: Uuid,
    actual: Option<&[String]>,
) -> anyhow::Result<()> {
    let copied: bool = sqlx::query_scalar(
        "SELECT EXISTS (
            SELECT FROM projects p JOIN release_intents i ON i.project_id = p.id
            CROSS JOIN LATERAL jsonb_each(i.stages) s
            WHERE p.organisation = $3 AND s.value->>'native_organisation' = $3
              AND jsonb_path_exists(i.stages, '$.*.native_intake')
              AND s.value ? 'native_intake' AND s.value ? 'native_files'
              AND ARRAY(SELECT value FROM jsonb_each_text(s.value->'native_files'))
                  <@ COALESCE($2::text[], ARRAY(
                      SELECT encode(sha256(convert_to(b.content, 'UTF8')), 'hex')
                      FROM artifact_files f JOIN blob_storage b ON b.id = f.file_content
                      WHERE f.artifact_staging_id = $1 AND f.category = 'deployment'
                  ))
         )",
    )
    .bind(upload)
    .bind(actual)
    .bind(organisation)
    .fetch_one(db)
    .await?;
    if copied {
        return Err(forest_domain::native_route::Refused(
            "copied intake deployment requires an independently approved native build",
        )
        .into());
    }
    Ok(())
}

/// Serialize every intent insert on the upload, not the public artifact. The
/// second statement takes a fresh READ COMMITTED snapshot after any lock wait.
/// Intake must also not adopt an upload already queued for ordinary execution.
pub async fn guard_upload(
    db: &mut PgConnection,
    artifact: Uuid,
    project: Uuid,
    native: Option<&Value>,
) -> anyhow::Result<()> {
    let upload: Option<Uuid> = sqlx::query_scalar(
        "SELECT artifact_id, pg_advisory_xact_lock(hashtextextended('forest:upload:' || artifact_id::text, 0))
         FROM artifacts WHERE id = $1",
    )
    .bind(artifact)
    .fetch_optional(&mut *db)
    .await?;
    let Some(upload) = upload else {
        // Legacy annotation-only releases have no backing upload.
        if native.is_some() {
            return Err(forest_domain::native_route::Refused("missing native upload").into());
        }
        return Ok(());
    };
    if !native.is_some_and(|s| {
        s.as_object().is_some_and(|stages| {
            stages
                .values()
                .any(|stage| stage["native_proposal"].is_string())
        }) || forest_domain::native_route::intake_stage(s).is_some()
    }) {
        let ordinary = native.is_none().then_some(project);
        if let Some(org) = require_unconsumed(&mut *db, upload, ordinary).await? {
            reject_intake_copy(db, &org, upload, None).await?;
        }
        return Ok(());
    }
    let used: bool = sqlx::query_scalar(
        "SELECT EXISTS (
            SELECT FROM artifacts a JOIN release_intents i ON i.artifact = a.id
            WHERE a.artifact_id = $1
         )",
    )
    .bind(upload)
    .fetch_one(db)
    .await?;
    if used {
        return Err(
            forest_domain::native_route::Refused("intake requires an unused upload").into(),
        );
    }
    Ok(())
}

/// The operator pins the clearance of the successful, non-promotable intake,
/// never its artifact. Recheck the committed head at every handoff.
pub async fn require_parity(
    conn: &mut PgConnection,
    route: &forest_domain::native_route::Route,
    proposal: &forest_domain::native_route::bootstrap::proposal::Proposal,
) -> anyhow::Result<()> {
    let scope = format!("{}.{}", route.environment, route.project_id);
    let allowed: bool = sqlx::query_scalar(
        "SELECT $1::timestamptz > clock_timestamp()
            AND $1::timestamptz <= clock_timestamp() + interval '24 hours'
            AND terraform_legacy_locator_available($2)
            AND EXISTS (SELECT FROM terraform_states t WHERE t.state_id=$2 AND t.id=$3
                AND encode(sha256(convert_to(t.content, 'UTF8')), 'hex')=$4
                AND NOT EXISTS (SELECT FROM terraform_states WHERE state_id=$2 AND id>$3))
            AND EXISTS (SELECT FROM release_intents i JOIN release_states r ON r.release_intent_id=i.id
                WHERE i.project_id=$5 AND r.destination_id=$6 AND r.mode='plan'
                  AND i.status='SUCCEEDED' AND r.status='SUCCEEDED' AND r.plan_output IS NOT NULL
                  AND r.stage_id=$9
                  AND i.stages->$9::text->>'native_intake'=$7
                  AND i.stages->$9::text->>'native_destination'=$6::uuid::text
                  AND i.artifact<>$8)",
    )
    .bind(proposal.expires_at.parse::<chrono::DateTime<chrono::Utc>>()
        .map_err(|_| forest_domain::native_route::Refused("invalid proposal expiry"))?)
    .bind(scope).bind(proposal.state_version).bind(&proposal.state_sha256)
    .bind(route.project_id).bind(route.destination_id).bind(&proposal.parity_sha256)
    .bind(route.approved_artifact()).bind(format!("plan-{}", route.destination))
    .fetch_one(conn).await?;
    if !allowed {
        return Err(forest_domain::native_route::Refused(
            "expired proposal, changed state or missing parity",
        )
        .into());
    }
    Ok(())
}

/// Lock the active phase and the published plan digest through the child handoff.
pub async fn proposal_authority(
    conn: &mut PgConnection,
    release: Uuid,
    intent: Uuid,
    route: &forest_domain::native_route::Route,
    job: &str,
    mode: &str,
    report: Option<&str>,
) -> anyhow::Result<(Uuid, Value, Value)> {
    let row = sqlx::query_as(
        "SELECT i.annotation_id, i.stages, i.stage_states
         FROM release_states r JOIN release_intents i ON i.id=r.release_intent_id
         JOIN release_jobs j ON j.release_state_id=r.release_id
         WHERE r.release_id=$1 AND i.id=$2 AND r.project_id=$3 AND i.project_id=$3
           AND r.destination_id=$4 AND i.artifact=$5 AND r.artifact_id=$5
           AND j.id=$6 AND j.attempt=1 AND r.mode=$7 AND r.stage_id=$9
           AND r.status='RUNNING' AND i.status='ACTIVE'
           AND ( ($7='plan' AND $8::text IS NULL)
                 OR ($7='deploy' AND EXISTS (
                     SELECT FROM release_states p WHERE p.release_intent_id=i.id
                     AND p.destination_id=$4 AND p.artifact_id=$5 AND p.mode='plan'
                     AND p.stage_id=$10 AND p.status='SUCCEEDED' AND p.plan_output=$8
                     AND i.stage_states->$10::text->'release_ids'=jsonb_build_array(p.release_id)
                 )))
         FOR SHARE OF r,i",
    )
    .bind(release)
    .bind(intent)
    .bind(route.project_id)
    .bind(route.destination_id)
    .bind(route.approved_artifact())
    .bind(job)
    .bind(mode)
    .bind(report)
    .bind(format!("{mode}-{}", route.destination))
    .bind(format!("plan-{}", route.destination))
    .fetch_optional(conn)
    .await?;
    row.ok_or_else(|| forest_domain::native_route::Refused("missing approved proposal job").into())
}

pub struct IntakeTargets(Vec<(Option<Uuid>, String)>);

impl IntakeTargets {
    pub fn contains(&self, id: Uuid, name: &str) -> bool {
        self.0
            .iter()
            .any(|(target, n)| *target == Some(id) || n == name)
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// A fresh upload, even with entirely new metadata or packaging, cannot turn
/// an intake destination into an ordinary release path. Require a new verified
/// route and its own plan. Unrelated destinations in the same org stay ordinary.
pub async fn intake_targets(pool: &PgPool, org: &str) -> Result<IntakeTargets, sqlx::Error> {
    matching_targets(pool, Some(org), None).await
}

/// Resolve either the organisation's reservations for admission or the exact
/// target of queued work. Older receipts pinned the name in `plan-<name>` and
/// the ID in the release state, not yet in the immutable stage.
async fn matching_targets(
    pool: &PgPool,
    org: Option<&str>,
    release: Option<Uuid>,
) -> Result<IntakeTargets, sqlx::Error> {
    sqlx::query_as(
        "WITH scope AS (
            SELECT $1::text AS org, NULL::uuid AS target, NULL::text AS destination WHERE $1 IS NOT NULL
            UNION ALL
            SELECT p.organisation, job.destination_id, d.name
            FROM release_states job JOIN projects p ON p.id = job.project_id
            LEFT JOIN destinations d ON d.id = job.destination_id AND d.organisation = p.organisation
            WHERE job.release_id = $2
         ), intake AS (
            SELECT scope.target, scope.destination,
                   COALESCE((s.value->>'native_destination')::uuid, r.destination_id) AS id,
                   COALESCE(s.value->>'native_destination_name', substr(s.key, 6)) AS name
            FROM scope JOIN projects p ON p.organisation = scope.org
            JOIN release_intents i ON i.project_id = p.id
            CROSS JOIN LATERAL jsonb_each(i.stages) s
            LEFT JOIN release_states r ON r.release_intent_id = i.id
            WHERE jsonb_path_exists(i.stages, '$.*.native_intake') AND s.value ? 'native_intake'
              AND COALESCE(s.value->>'native_organisation', p.organisation) = scope.org
         )
         SELECT DISTINCT id, name FROM intake
         WHERE target IS NULL OR target = id OR destination = name",
    )
    .bind(org)
    .bind(release)
    .fetch_all(pool)
    .await
    .map(IntakeTargets)
}

async fn check_unreceipted_target(pool: &PgPool, release: Uuid) -> anyhow::Result<()> {
    if !matching_targets(pool, None, Some(release))
        .await?
        .is_empty()
    {
        return Err(forest_domain::native_route::Refused(
            "former intake destination requires an independently approved native build",
        )
        .into());
    }
    Ok(())
}

/// An intake remains non-promotable even after the operator removes the binding.
pub async fn releasable_annotation(
    db: &PgPool,
    artifact: Uuid,
) -> Result<Option<(Uuid, Uuid)>, sqlx::Error> {
    sqlx::query_as(
        "SELECT a.id, a.project_id FROM annotations a
         LEFT JOIN artifacts candidate ON candidate.id = a.artifact_id
         WHERE a.artifact_id = $1 AND NOT EXISTS (
            SELECT FROM release_intents i
            WHERE i.artifact = $1 AND jsonb_path_exists(i.stages, '$.*.native_intake')
         ) AND NOT EXISTS (
            SELECT FROM artifacts burned JOIN release_intents i ON i.artifact = burned.id
            WHERE burned.artifact_id = candidate.artifact_id
              AND jsonb_path_exists(i.stages, '$.*.native_intake')
         )",
    )
    .bind(artifact)
    .fetch_optional(db)
    .await
}

/// Both execution paths carry a release identity. A missing row is not a legacy release.
pub async fn execution_receipt(
    pool: &PgPool,
    release: Uuid,
    artifact: Uuid,
) -> anyhow::Result<(Uuid, Option<String>)> {
    let (project, receipt): (Uuid, Option<String>) = sqlx::query_as(
        "SELECT i.project_id, jsonb_path_query_first(i.stages, '$.*.native_receipt') #>> '{}'
         FROM release_states r JOIN release_intents i ON i.id = r.release_intent_id
         WHERE r.release_id = $1 AND r.artifact_id = $2 AND i.artifact = $2
           AND r.project_id = i.project_id",
    )
    .bind(release)
    .bind(artifact)
    .fetch_one(pool)
    .await?;
    if receipt.is_none() {
        check_unreceipted_target(pool, release).await?;
    }
    Ok((project, receipt))
}

#[derive(sqlx::FromRow)]
pub struct Dispatch {
    pub branch: Option<String>,
    pub organisation: String,
    pub project: String,
    pub annotation_id: Uuid,
    pub stage: Option<String>,
    pub stages: Option<Value>,
    pub states: Option<Value>,
    pub active: bool,
}

/// A receipt survives removal of the operator catalog. Do not fetch the full DAG for ordinary jobs.
pub async fn dispatch(pool: &PgPool, release: Uuid) -> anyhow::Result<Dispatch> {
    let job: Dispatch = sqlx::query_as(
        "SELECT a.ref->>'commit_branch' AS branch, p.organisation, p.project, i.annotation_id,
                r.stage_id AS stage, i.status = 'ACTIVE' AS active,
                CASE WHEN guarded THEN i.stages END AS stages,
                CASE WHEN guarded THEN i.stage_states END AS states
         FROM release_states r
         JOIN release_intents i ON i.id = r.release_intent_id AND i.project_id = r.project_id AND i.artifact = r.artifact_id
         JOIN annotations a ON a.id = i.annotation_id
         JOIN projects p ON p.id = i.project_id
         CROSS JOIN LATERAL (SELECT jsonb_path_exists(i.stages, '$.*.native_receipt') AS guarded) guard
         WHERE r.release_id = $1"
    ).bind(release).fetch_one(pool).await?;
    if job.stages.is_none() {
        check_unreceipted_target(pool, release).await?;
    }
    Ok(job)
}
