//! GitHub source authority for ordinary pipeline releases. Never inferred from
//! a branch label, a project name, or the continued existence of a trigger.
use std::collections::HashMap;

use anyhow::Context;
use forest_domain::{
    github_source::{CONFIG, DESTINATION_ID, Deployment, Revision, same_revision},
    native_route::Refused,
    release_pipelines::PipelineStages,
};
use serde_json::{Value, json};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

/// The project row serializes concurrent deliveries. A crash after annotation
/// but before triggering must resume the original upload and slug.
pub async fn previous(
    conn: &mut PgConnection,
    project: Uuid,
    metadata: &Value,
    source: &Value,
    reference: &Value,
) -> anyhow::Result<Option<String>> {
    let previous = sqlx::query!(
        r#"SELECT slug, metadata, ref AS reference
         FROM annotations WHERE project_id=$1 AND actor_type='service_account' AND actor_id=$5
           AND source->>'source_type'=$3::jsonb->>'source_type'
           AND metadata->>'forest_native_destination'=$2::jsonb->>'forest_native_destination'
           AND metadata->>'forest_pr_number' IS NOT DISTINCT FROM $2::jsonb->>'forest_pr_number'
           AND ref->>'commit_sha'=$4::jsonb->>'commit_sha'"#,
        project,
        metadata,
        source,
        reference,
        Uuid::nil()
    )
    .fetch_optional(conn)
    .await?;
    match previous {
        None => Ok(None),
        Some(record)
            if same_revision((&record.metadata, &record.reference), (metadata, reference)) =>
        {
            Ok(Some(record.slug))
        }
        _ => Err(Refused("conflicting GitHub revision").into()),
    }
}

pub async fn started(conn: &mut PgConnection, annotation: Uuid) -> sqlx::Result<bool> {
    sqlx::query_scalar!(
        r#"SELECT EXISTS(SELECT FROM release_intents WHERE annotation_id=$1) AS "started!""#,
        annotation
    )
    .fetch_one(conn)
    .await
}

pub async fn requires_person(conn: &mut PgConnection, intent: Uuid) -> sqlx::Result<bool> {
    sqlx::query_scalar!(
        r#"SELECT EXISTS(SELECT FROM release_intents WHERE id=$1
        AND jsonb_path_exists(stages, '$.*.forest_github_destination')) AS "github!""#,
        intent
    )
    .fetch_one(conn)
    .await
}

pub struct Bound {
    pub deployment: Deployment,
    pub snapshot: Value,
    pub inputs: HashMap<String, String>,
    pub destination_id: Uuid,
}

/// Admission takes the project lock first. Dispatch and execution repeat the
/// same read and compare to the immutable snapshot, including policy consent.
pub async fn load(
    conn: &mut PgConnection,
    project: Uuid,
    artifact: Uuid,
    annotation: Uuid,
) -> anyhow::Result<Bound> {
    let policies = sqlx::query!(
        "SELECT enabled, config FROM policies WHERE project_id=$1
           AND policy_type='branch_restriction' ORDER BY id FOR SHARE",
        project
    )
    .fetch_all(&mut *conn)
    .await?;
    let live = sqlx::query!(
        r#"SELECT p.project,e.name AS environment,d.id AS destination_id,d.name AS destination,
                d.metadata AS inputs,rp.stages,a.source->>'source_type' AS "source!",
                a.metadata,a.ref AS reference,a.deployment_items AS "items!",
                encode(sha256(convert_to(jsonb_build_array(a.id,a.actor_id,a.source,a.ref,
                    a.metadata - 'forest_pr_plan_state' - 'forest_pr_plan_summary' - 'forest_pr_plan_diff' - 'forest_pr_plan_failure',
                    a.deployment_items,p.organisation,e.id,d.id,d.metadata,rp.id,rp.stages)::text,'UTF8')),'hex') AS "fingerprint!"
         FROM projects p
         JOIN annotations a ON a.project_id=p.id AND a.id=$3 AND a.artifact_id=$2
         JOIN artifacts ar ON ar.id=a.artifact_id
         JOIN artifact_staging upload ON upload.artifact_id=ar.artifact_id
           AND upload.actor_type=a.actor_type AND upload.actor_id=a.actor_id
         JOIN destinations d ON d.organisation=p.organisation AND d.name=a.metadata->>'forest_native_destination'
         JOIN environments e ON e.id=d.environment_id AND e.organisation=p.organisation AND e.name=d.environment
         JOIN release_pipelines rp ON rp.project_id=p.id AND rp.enabled AND rp.name=
             CASE WHEN a.metadata ? 'forest_pr_preview' THEN d.name || '-preview' ELSE d.name END
         WHERE p.id=$1 AND a.actor_type='service_account' AND a.actor_id=$4
           AND a.deployment_items IS NOT NULL AND a.source->>'source_type' IS NOT NULL
           AND d.type_organisation='forest' AND d.type_name='terraform' AND d.type_version=1
           AND d.metadata ? 'forest_github_source' AND NOT (d.metadata ? 'forest_native_preview')
           AND d.metadata->>'forest_release_project_id'=p.id::text
           AND d.metadata->>'terraform_lock_file'='require' AND d.metadata ? 'forest_opentofu_versions'
           AND ((d.metadata ? 'forest_plan_secret' AND d.metadata ? 'forest_apply_secret') OR
                (d.metadata ? 'forest_plan_provider_env' AND d.metadata ? 'forest_apply_provider_env') OR
                (d.metadata ? 'forest_plan_private_inputs_secret' AND
                 d.metadata ? 'forest_apply_private_inputs_secret'))
           AND NOT EXISTS (SELECT FROM annotations other WHERE other.artifact_id=$2 AND other.id<>a.id)
         FOR SHARE OF p,a,d,e,rp,ar,upload"#,
        project, artifact, annotation, Uuid::nil()
    ).fetch_optional(&mut *conn).await?.ok_or(Refused("missing GitHub producer, owner, phase credentials or pipeline"))?;
    let inputs: HashMap<String, String> = serde_json::from_value(live.inputs)?;
    let metadata = serde_json::from_value(live.metadata)?;
    let deployment = Revision {
        project: &live.project,
        environment: &live.environment,
        destination: &live.destination,
        destination_id: live.destination_id,
        source: &live.source,
        metadata: &metadata,
        reference: &live.reference,
        items: &live.items,
    }
    .bind(&inputs[CONFIG])
    .map_err(|_| Refused("GitHub revision does not match destination"))?;
    if !deployment.permits(policies.iter().filter(|p| p.enabled).map(|p| &p.config)) {
        return Err(Refused("missing or denying GitHub branch restriction").into());
    }
    // A broad trigger matching the same webhook is not consent to run this
    // destination. Require the exact opt-in even on a redelivered annotation.
    let branch = deployment.branch_pattern();
    let source = format!("^{}$", live.source);
    sqlx::query_scalar!(
        "SELECT id FROM triggers WHERE project_id=$1 AND enabled
        AND branch_pattern=$2 AND source_type_pattern=$3 AND use_pipeline AND NOT force_release
        AND target_environments=ARRAY[$4::text] AND cardinality(target_destinations)=0
        AND title_pattern IS NULL AND author_pattern IS NULL AND commit_message_pattern IS NULL
        FOR SHARE",
        project,
        branch,
        source,
        live.environment
    )
    .fetch_optional(conn)
    .await?
    .ok_or(Refused("missing exact GitHub trigger"))?;
    let stages: PipelineStages =
        serde_json::from_value(live.stages).map_err(|_| Refused("invalid GitHub pipeline"))?;
    deployment
        .validate_pipeline(&stages)
        .map_err(|_| Refused("GitHub pipeline must be a terminal preview or manual release"))?;
    let mut snapshot = serde_json::to_value(stages)?;
    let plan = &mut snapshot[format!("plan-{}", live.destination)];
    plan[DESTINATION_ID] = json!(live.destination_id);
    if deployment.proposed {
        plan["forest_github_protected_lock"] = json!(
            metadata
                .get("forest_github_protected_lock")
                .is_some_and(|s| s == "true")
        );
    }
    plan["forest_github_authority"] = Value::String(live.fingerprint);
    Ok(Bound {
        deployment,
        snapshot,
        inputs,
        destination_id: live.destination_id,
    })
}

/// A configured destination refuses untrusted work, even if queued before
/// cutover. Conversely, removing configuration never unguards a frozen job.
pub async fn execution(
    pool: &PgPool,
    release: Uuid,
    artifact: Uuid,
) -> anyhow::Result<Option<Bound>> {
    let Some(job) = sqlx::query!(
        r#"SELECT i.project_id,i.annotation_id,r.destination_id,i.stages,i.stage_states,r.stage_id,r.mode,i.status
           FROM release_states r JOIN release_intents i ON i.id=r.release_intent_id
           JOIN destinations d ON d.id=r.destination_id
           WHERE r.release_id=$1 AND r.artifact_id=$2 AND i.artifact=$2 AND r.project_id=i.project_id
             AND (d.metadata ? 'forest_github_source' OR jsonb_path_exists(i.stages, '$.*.forest_github_destination'))"#,
        release, artifact
    ).fetch_optional(pool).await? else { return Ok(None) };
    let mut tx = pool.begin().await?;
    let bound = load(&mut tx, job.project_id, artifact, job.annotation_id).await?;
    let target = &bound.deployment;
    if target.proposed
        && bound.snapshot[format!("plan-{}", target.destination)]["forest_github_protected_lock"]
            != true
    {
        return Err(
            Refused("a proposed plan must retain the protected branch provider lock").into(),
        );
    }
    let states = job
        .stage_states
        .ok_or(Refused("missing GitHub stage states"))?;
    let stage = format!("{}-{}", job.mode, target.destination);
    let plan = &states[format!("plan-{}", target.destination)];
    let allowed = match job.mode.as_str() {
        "plan" => plan["approval_status"].is_null(),
        "deploy" => {
            !target.proposed
                && plan["status"] == "SUCCEEDED"
                && plan["approval_status"] == "APPROVED"
                && plan["approved_by"]
                    .as_str()
                    .is_some_and(|s| !s.trim().is_empty())
                && plan["approval_at"].is_string()
        }
        _ => false,
    };
    if !allowed
        || job.status != "ACTIVE"
        || job.stages.as_ref() != Some(&bound.snapshot)
        || job.destination_id != bound.destination_id
        || job.stage_id.as_deref() != Some(&stage)
        || states[&stage]["status"] != "ACTIVE"
        || states[&stage]["release_ids"] != json!([release])
    {
        return Err(Refused("GitHub deployment authority or approval changed").into());
    }
    tx.commit().await?;
    Ok(Some(bound))
}

/// A project binding chooses either the legacy locator or the scoped one.
/// Neither a binding nor a state head is created for proposed releases.
pub async fn state_head(
    conn: &mut PgConnection,
    destination_id: Uuid,
    organisation: &str,
    name: &str,
    environment: &str,
    project: &str,
    legacy: &str,
    scoped: &str,
    content: bool,
) -> anyhow::Result<(i64, Option<String>)> {
    sqlx::query_as(
        "WITH scope AS MATERIALIZED (
           SELECT CASE WHEN b.destination = d.name THEN $4 ELSE $5 END AS state_id
           FROM destinations d JOIN terraform_state_bindings b ON b.state_id = $4
           WHERE d.id = $1 AND d.organisation = $2 AND d.name = $3
             AND d.organisation = b.organisation AND d.environment = $6
             AND d.metadata ->> 'forest_release_project_id' = $7
             AND d.metadata ? 'forest_github_source'
         )
         SELECT s.id, CASE WHEN $8 AND octet_length(s.content) <= $9 THEN s.content END
         FROM scope CROSS JOIN LATERAL (
           SELECT id, content FROM terraform_states WHERE state_id = scope.state_id
           ORDER BY id DESC LIMIT 1
         ) s WHERE terraform_legacy_locator_available(scope.state_id)",
    )
    .bind(destination_id)
    .bind(organisation)
    .bind(name)
    .bind(legacy)
    .bind(scoped)
    .bind(environment)
    .bind(project)
    .bind(content)
    .bind(16 * 1024 * 1024)
    .fetch_one(conn)
    .await
    .context("read the proposed plan's plaintext state head")
}
