use std::collections::HashMap;

use crate::repositories::error::DbError;
use crate::services::artifact_staging_registry::{
    ArtifactStagingRegistry, ArtifactStagingRegistryState,
};
use anyhow::Context;
use forest_domain::github_source::{DESTINATION_ID, PUSH, TARGET};
use forest_domain::{
    native_route::{Catalog, QueuedTarget, Refused, Route},
    projects::{ProjectMetadata, ProjectRecord},
    release_pipelines::{PipelineStages, StageConfig, StageType, init_stage_states},
};
use forest_models::{Destination, OrganisationName, ProjectName, ReleaseStatus};
use forest_persistence::{native_route, repositories::github_source};
use serde::{Deserialize, Serialize};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use crate::{
    State,
    actor::Actor,
    services::{artifact_staging_registry::ArtifactID, destination_selector},
};

/// What a caller asked for doesn't exist. The gRPC layer answers it with
/// NOT_FOUND, so a mistyped slug or project is not reported as a server fault.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct NotFound(pub String);

#[derive(Clone)]
pub struct ReleaseRegistry {
    db: PgPool,
    routes: Catalog,
    artifacts: ArtifactStagingRegistry,
}

#[derive(Clone, Copy)]
pub enum Routing {
    Explicit(bool),
    Trigger(bool),
}

enum PipelineSelection<'a> {
    Native(&'a Route, Vec<(String, String)>),
    GitHub(&'a str),
    Ordinary(PipelineStages),
}

fn pin_stored_files(snapshot: &mut serde_json::Value, pins: Vec<(String, String)>) {
    if pins.is_empty() {
        return;
    }
    let stage = forest_domain::native_route::intake_stage(snapshot)
        .expect("copy pins are only produced for intake")
        .to_owned();
    for (name, pin) in pins {
        snapshot[&stage]["native_files"][name] = serde_json::Value::String(pin);
    }
}

// A second annotation can target a different project. Serialize insertion
// on the artifact itself, not just its original project.
async fn lock_for_annotation(conn: &mut PgConnection, artifact: Uuid) -> sqlx::Result<()> {
    sqlx::query("SELECT id FROM artifacts WHERE id=$1 FOR UPDATE")
        .bind(artifact)
        .execute(conn)
        .await?;
    Ok(())
}

async fn reject_proposal_alias(
    conn: &mut PgConnection,
    artifact: Uuid,
    annotation: Uuid,
) -> anyhow::Result<()> {
    if forest_persistence::repositories::pr_preview::conflicting_proposal(
        conn, artifact, annotation,
    )
    .await?
    {
        return Err(Refused("cannot release another annotation of a proposed upload").into());
    }
    Ok(())
}

// Lock the project before the artifact, as annotate does. The project FK
// takes KEY SHARE for new pipelines; lock existing pipelines too, including
// disabled ones that could otherwise be enabled for the same environment.
// Only then take a fresh READ COMMITTED snapshot for both absence checks.
async fn lock_intake_scope(
    conn: &mut PgConnection,
    project: Uuid,
    artifact: Uuid,
) -> anyhow::Result<()> {
    let found = sqlx::query("SELECT id FROM projects WHERE id=$1 FOR UPDATE")
        .bind(project)
        .fetch_optional(&mut *conn)
        .await?;
    if found.is_none() {
        return Err(Refused("missing native project").into());
    }
    let locked = sqlx::query(
        "SELECT rp.id FROM artifacts ar JOIN release_pipelines rp ON rp.project_id=$1
         WHERE ar.id=$2 ORDER BY rp.id FOR SHARE OF ar,rp",
    )
    .bind(project)
    .bind(artifact)
    .execute(conn)
    .await?;
    if locked.rows_affected() == 0 {
        return Err(Refused("missing native artifact or pipeline").into());
    }
    Ok(())
}

/// Called under the job fence. Keep the live route locked until the child
/// handoff or result transaction commits. The frozen receipt alone cannot
/// attest that the operator still allows this particular preview.
pub(crate) async fn check_live_intake(
    conn: &mut PgConnection,
    release: Uuid,
) -> anyhow::Result<chrono::DateTime<chrono::Utc>> {
    let (intent, project, destination, artifact, stage): (Uuid, Uuid, Uuid, Uuid, String) =
        sqlx::query_as(
            "SELECT release_intent_id,project_id,destination_id,artifact_id,stage_id
             FROM release_states WHERE release_id=$1 AND mode='plan' AND stage_id IS NOT NULL
               AND status IN ('RUNNING','SUCCEEDED') FOR SHARE",
        )
        .bind(release)
        .fetch_optional(&mut *conn)
        .await?
        .ok_or(Refused("missing active intake release"))?;

    lock_intake_scope(conn, project, artifact).await?;
    let (annotation, fingerprint, organisation, admitted_until): (Uuid, String, String, chrono::DateTime<chrono::Utc>) = sqlx::query_as(
        "SELECT annotation_id, stages->$2->>'native_authority', stages->$2->>'native_organisation',
                (stages->$2->>'native_cleared_until')::timestamptz
         FROM release_intents
         WHERE id=$1 AND status='ACTIVE' AND project_id=$3 AND artifact=$4
           AND stages->$2->>'native_authority' IS NOT NULL
           AND stages->$2->>'native_organisation' IS NOT NULL
           AND (stages->$2->>'native_cleared_until')::timestamptz > clock_timestamp()
           AND stages->$2->>'native_destination'=$6::uuid::text
           AND 'plan-' || (stages->$2->>'native_destination_name')=$2
           AND stages->$2->>'native_receipt' IS NOT NULL AND stages->$2->>'native_intake' IS NOT NULL
           AND stage_states->$2->>'status'='ACTIVE'
           AND stage_states->$2->'release_ids'=jsonb_build_array($5::uuid)
           AND stage_states->$2->>'approval_status' IS NULL
         FOR SHARE",
    )
    .bind(intent)
    .bind(&stage)
    .bind(project)
    .bind(artifact)
    .bind(release)
    .bind(destination)
    .fetch_optional(&mut *conn)
    .await?
    .ok_or(Refused("missing active intake authority"))?;

    let live = native_route::authority(conn, project, destination, artifact, annotation)
        .await?
        .ok_or(Refused("missing or ambiguous intake authority"))?;
    if fingerprint != live.fingerprint
        || organisation != live.organisation
        || stage.strip_prefix("plan-") != Some(live.destination.as_str())
    {
        return Err(Refused("intake authority changed").into());
    }
    Ok(admitted_until)
}

impl ReleaseRegistry {
    #[allow(clippy::too_many_arguments)]
    pub async fn annotate(
        &self,
        artifact_id: &ArtifactID,
        slug: &str,
        metadata: &HashMap<String, String>,
        source: &Source,
        context: &ArtifactContext,
        organisation: &str,
        project: &str,
        reference: &Reference,
        actor: &Actor,
        deployment_items: &[forest_domain::direct_route::DeploymentItem],
    ) -> anyhow::Result<ReleaseAnnotation> {
        let mut metadata = metadata.clone();
        forest_domain::pr_preview::strip_plan_results(&mut metadata);
        let trusted = metadata.contains_key(TARGET);
        if trusted
            != (source.source_type.as_deref() == Some(PUSH)
                || metadata
                    .get(forest_domain::pr_preview::MARKER_KEY)
                    .is_some_and(|m| m == "native"))
            || metadata.contains_key(DESTINATION_ID)
            || (trusted
                && !matches!(actor, Actor::ServiceAccount { service_account_id } if service_account_id.is_nil()))
        {
            return Err(Refused("invalid GitHub producer or reserved metadata").into());
        }
        let mut metadata = serde_json::to_value(metadata)?;
        let deployment_items = serde_json::to_value(deployment_items)?;
        let source = serde_json::to_value(source)?;
        let context = serde_json::to_value(context)?;
        let reference = serde_json::to_value(reference)?;

        let mut tx = self.db.begin().await.context("tx annotate")?;

        let project_id = sqlx::query!(
            "
                SELECT id
                FROM projects
                WHERE
                        organisation = $1
                    AND project = $2
                FOR UPDATE
            ",
            organisation,
            project
        )
        .fetch_optional(&mut *tx)
        .await
        .context("get project")?;

        let project_id = match project_id {
            Some(rec) => rec.id,
            None => {
                let rec = sqlx::query!(
                    "
                   INSERT INTO projects (
                       organisation,
                       project
                   ) VALUES (
                       $1,
                       $2
                   ) RETURNING id
                   ",
                    organisation,
                    project
                )
                .fetch_one(&mut *tx)
                .await
                .map_err(DbError::from)?;

                rec.id
            }
        };

        if trusted {
            // The producer names the destination. Pin its server-owned ID
            // before accepting the revision, including interrupted deliveries.
            let id = sqlx::query_scalar!(
                "SELECT id FROM destinations WHERE organisation=$1 AND name=$2 FOR SHARE",
                organisation,
                metadata[TARGET]
                    .as_str()
                    .context("missing GitHub destination")?
            )
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(Refused("missing GitHub destination"))?;
            metadata[DESTINATION_ID] = serde_json::json!(id);
            if let Some(previous) =
                github_source::previous(&mut tx, project_id, &metadata, &source, &reference).await?
            {
                tx.commit().await?;
                return self.get_release_annotation_by_slug(&previous).await;
            }
        }
        lock_for_annotation(&mut tx, *artifact_id).await?;
        forest_persistence::repositories::pr_preview::check_annotation(
            &mut tx,
            *artifact_id,
            trusted
                || metadata
                    .get(forest_domain::pr_preview::MARKER_KEY)
                    .is_some(),
        )
        .await?;

        let actor_id = actor.actor_id();
        let actor_type = actor.actor_type();

        let annotation_rec = sqlx::query!(
            "
                INSERT INTO annotations (
                    artifact_id,
                    slug,
                    metadata,
                    source,
                    context,
                    project_id,
                    ref,
                    actor_id,
                    actor_type,
                    deployment_items
                ) VALUES (
                    $1,
                    $2,
                    $3,
                    $4,
                    $5,
                    $6,
                    $7,
                    $8,
                    $9,
                    $10
                )
                RETURNING id, created
            ",
            artifact_id,
            slug,
            metadata,
            source,
            context,
            project_id,
            reference,
            actor_id,
            actor_type,
            deployment_items,
        )
        .fetch_one(&mut *tx)
        .await
        .context("annotate (db)")?;

        if trusted {
            github_source::load(&mut tx, project_id, *artifact_id, annotation_rec.id).await?;
        }
        tx.commit().await.context("annotate (db/tx)")?;

        Ok(ReleaseAnnotation {
            id: annotation_rec.id,
            artifact_id: *artifact_id,
            slug: slug.to_string(),
            metadata: serde_json::from_value(metadata).context("metadata")?,
            source: serde_json::from_value(source).context("source")?,
            context: serde_json::from_value(context).context("context")?,
            reference: serde_json::from_value(reference).context("ref")?,
            project: Project {
                organisation: organisation.to_string(),
                project: project.to_string(),
            },
            destinations: Vec::new(),
            created_at: annotation_rec.created,
        })
    }

    pub async fn release(
        &self,
        artifact_id: &ArtifactID,
        destinations: Vec<String>,
        environments: Vec<String>,
        actor: &Actor,
        event_store: &crate::services::release_event_store::ReleaseEventStore,
        force: bool,
        routing: Routing,
        pipeline_registry: &crate::services::release_pipeline::ReleasePipelineRegistry,
    ) -> anyhow::Result<CreatedReleaseIntent> {
        self.release_inner(
            artifact_id,
            destinations,
            environments,
            actor,
            event_store,
            force,
            routing,
            pipeline_registry,
            false,
        )
        .await
    }

    pub async fn release_validation(
        &self,
        artifact_id: &ArtifactID,
        destinations: Vec<String>,
        environments: Vec<String>,
        actor: &Actor,
        event_store: &crate::services::release_event_store::ReleaseEventStore,
        pipeline_registry: &crate::services::release_pipeline::ReleasePipelineRegistry,
    ) -> anyhow::Result<CreatedReleaseIntent> {
        self.release_inner(
            artifact_id,
            destinations,
            environments,
            actor,
            event_store,
            false,
            Routing::Explicit(false),
            pipeline_registry,
            true,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn release_inner(
        &self,
        artifact_id: &ArtifactID,
        destinations: Vec<String>,
        environments: Vec<String>,
        actor: &Actor,
        event_store: &crate::services::release_event_store::ReleaseEventStore,
        force: bool,
        routing: Routing,
        pipeline_registry: &crate::services::release_pipeline::ReleasePipelineRegistry,
        validation_only: bool,
    ) -> anyhow::Result<CreatedReleaseIntent> {
        let (annotation_id, project_id) =
            native_route::releasable_annotation(&self.db, *artifact_id)
                .await?
                .ok_or(Refused(
                    "missing annotation or already consumed intake artifact",
                ))?;

        let (organisation, project) = self.get_project_context(&project_id).await?;
        if validation_only && (!matches!(routing, Routing::Explicit(false)) || force) {
            return Err(
                Refused("validation-only releases must be direct and cannot use force").into(),
            );
        }
        let metadata = forest_persistence::repositories::pr_preview::annotation_preview_metadata(
            &self.db,
            annotation_id,
        )
        .await?
        .ok_or(Refused("missing release annotation"))?;
        if metadata.contains_key(DESTINATION_ID) {
            let [environment] = environments.as_slice() else {
                return Err(Refused("expected one GitHub environment").into());
            };
            if validation_only
                || force
                || !destinations.is_empty()
                || !matches!(routing, Routing::Trigger(true))
                || !matches!(actor, Actor::ServiceAccount { service_account_id } if service_account_id.is_nil())
            {
                return Err(Refused("GitHub releases require a signed pipeline trigger").into());
            }
            return self
                .release_with_pipeline(
                    artifact_id,
                    &annotation_id,
                    &project_id,
                    &organisation,
                    &project,
                    actor,
                    event_store,
                    PipelineSelection::GitHub(environment),
                )
                .await;
        }
        let preview = forest_domain::pr_preview::PullRequestPreview::from_metadata(&metadata)
            .map_err(|_| Refused("invalid pull request preview metadata"))?;
        if preview.is_some()
            && (validation_only
                || force
                || !matches!(routing, Routing::Explicit(true) | Routing::Trigger(true)))
        {
            return Err(Refused("pull request previews require a plan-only pipeline").into());
        }

        if self.routes.enrolled(project_id, &organisation, &project) {
            if preview.is_some() {
                return Err(
                    Refused("pull request previews cannot use protected native routes").into(),
                );
            }
            if validation_only {
                return Err(Refused(
                    "validation-only releases are not supported for protected native routes",
                )
                .into());
            }
            let route = self.routes.select(
                project_id,
                &environments,
                &destinations,
                matches!(routing, Routing::Explicit(true)) && !force,
            )?;
            let pins = self
                .artifacts
                .verified_copy_pins(*artifact_id, route)
                .await?;
            return self
                .release_with_pipeline(
                    artifact_id,
                    &annotation_id,
                    &project_id,
                    &organisation,
                    &project,
                    actor,
                    event_store,
                    PipelineSelection::Native(route, pins),
                )
                .await;
        }

        if matches!(routing, Routing::Explicit(true) | Routing::Trigger(true)) {
            let pipeline = if preview.is_some() {
                pipeline_registry
                    .get_enabled_plan_only_for_project(&project_id)
                    .await
                    .context("check for preview pipeline")?
                    .context("no enabled plan-only release pipeline found for this project")?
            } else {
                pipeline_registry
                    .get_enabled_for_project(&project_id)
                    .await
                    .context("check for pipeline")?
                    .context("no enabled release pipeline found for this project")?
            };

            let stages: PipelineStages =
                serde_json::from_value(pipeline.stages).context("parse pipeline stages")?;
            if preview.is_some()
                && forest_domain::pr_preview::validate_plan_only_pipeline(&stages).is_err()
            {
                return Err(Refused(
                    "pull request previews require a plan-only pipeline with automatic plans",
                )
                .into());
            }
            self.check_unbound_pipeline(&organisation, project_id, artifact_id, &stages)
                .await?;
            return self
                .release_with_pipeline(
                    artifact_id,
                    &annotation_id,
                    &project_id,
                    &organisation,
                    &project,
                    actor,
                    event_store,
                    PipelineSelection::Ordinary(stages),
                )
                .await;
        }

        let declared = destination_selector::recorded_declaration(&self.db, artifact_id)
            .await
            .unwrap_or_default()
            .unwrap_or_default();

        let destination_recs = self
            .resolve_destinations(
                &organisation,
                project_id,
                &destinations,
                &environments,
                &declared,
            )
            .await?;
        self.reject_reserved(&organisation, &destination_recs)
            .await?;
        if validation_only {
            if destination_recs.len() != 1 {
                return Err(Refused("validation requires exactly one destination").into());
            }
            if destination_recs[0].destination_type != forest_domain::native_route::TERRAFORM {
                return Err(Refused("validation requires a forest/terraform@1 destination").into());
            }
        }

        let actor_id = actor.actor_id();
        let actor_type = actor.actor_type();

        let mut scope = event_store.events.begin_transaction().await?;
        native_route::guard_upload(scope.tx(), *artifact_id, project_id, None).await?;
        reject_proposal_alias(scope.tx(), *artifact_id, annotation_id).await?;
        let release_intent = sqlx::query!(
            "
            INSERT INTO release_intents (
                artifact,
                annotation_id,
                project_id,
                actor_id,
                actor_type
            ) VALUES (
                $1,
                $2,
                $3,
                $4,
                $5
            )
            RETURNING id
            ",
            artifact_id,
            annotation_id,
            project_id,
            actor_id,
            actor_type,
        )
        .fetch_one(&mut **scope.tx())
        .await
        .context("create release_intent")?;
        let mut created_releases = Vec::new();
        if validation_only {
            let dest = destination_recs
                .first()
                .context("validation requires exactly one destination")?;
            let release_id = Uuid::now_v7();
            sqlx::query(
                "INSERT INTO release_states (
                     release_id, release_intent_id, project_id, destination_id,
                     artifact_id, status, mode, runner_id, last_heartbeat_at
                 ) VALUES ($1, $2, $3, $4, $5, 'VALIDATING', 'validate', 'validation', now())",
            )
            .bind(release_id)
            .bind(release_intent.id)
            .bind(project_id)
            .bind(dest.id)
            .bind(*artifact_id)
            .execute(&mut **scope.tx())
            .await
            .context("insert validation release_states")?;
            sqlx::query(
                "INSERT INTO release_events (
                     release_id, event_type, payload, actor_id, actor_type
                 ) VALUES ($1, 'release.requested', '{}', $2, $3)",
            )
            .bind(release_id)
            .bind(actor_id)
            .bind(actor_type)
            .execute(&mut **scope.tx())
            .await
            .context("insert release.requested event")?;
            created_releases.push(CreatedRelease {
                release_id,
                destination: dest.name.clone(),
                environment: dest.environment.clone(),
                destination_id: dest.id,
            });
        }

        crate::persistence::repositories::release_intent_display_capture::capture(
            &mut scope,
            &[release_intent.id],
        )
        .await?;
        scope.commit().await?;

        if !validation_only {
            for dest in &destination_recs {
                use crate::services::release_event_store::CreateReleaseParams;

                let release_id = event_store
                    .create_release(CreateReleaseParams {
                        release_intent_id: release_intent.id,
                        project_id,
                        destination_id: dest.id,
                        artifact_id: *artifact_id,
                        actor: actor.clone(),
                        force,
                        stage_id: None,
                        validation_only: false,
                    })
                    .await
                    .context(anyhow::anyhow!(
                        "create release: {} to {}",
                        artifact_id,
                        dest.id
                    ))?;

                created_releases.push(CreatedRelease {
                    release_id,
                    destination: dest.name.clone(),
                    environment: dest.environment.clone(),
                    destination_id: dest.id,
                });
            }
        }

        Ok(CreatedReleaseIntent {
            release_intent_id: release_intent.id,
            releases: created_releases,
            organisation,
            project,
            activated_stages: Vec::new(),
        })
    }

    async fn reject_reserved(
        &self,
        organisation: &str,
        targets: &[DestinationRec],
    ) -> anyhow::Result<()> {
        let former = native_route::intake_targets(&self.db, organisation).await?;
        if targets.iter().any(|d| {
            self.routes.reserved(organisation, d.id, &d.name) || former.contains(d.id, &d.name)
        }) {
            return Err(Refused("destination reserved for a native pipeline").into());
        }
        Ok(())
    }

    async fn check_unbound_pipeline(
        &self,
        org: &str,
        project_id: Uuid,
        artifact: &Uuid,
        stages: &PipelineStages,
    ) -> anyhow::Result<()> {
        let former = native_route::intake_targets(&self.db, org).await?;
        if !self.routes.protects_org(org) && former.is_empty() {
            return Ok(());
        }
        let envs: Vec<_> = stages
            .values()
            .filter_map(|s| match &s.config {
                StageConfig::Plan { environment, .. } | StageConfig::Deploy { environment } => {
                    Some(environment.clone())
                }
                _ => None,
            })
            .collect();
        let mut candidates = self
            .destination_candidates(org, project_id, &[], &envs)
            .await?;
        candidates
            .retain(|d| self.routes.reserved(org, d.id, &d.name) || former.contains(d.id, &d.name));
        if candidates.is_empty() {
            return Ok(());
        }
        let declared = destination_selector::recorded_declaration(&self.db, artifact)
            .await?
            .unwrap_or_default();
        // A stage matching nothing is still the coordinator's decision. A match
        // on a reserved destination, including implicit fan-out, is ours.
        for target in candidates {
            let env = target.environment.as_str();
            if destination_selector::narrow_to_declared(vec![&target], &declared, env, |rec| {
                (rec.name.as_str(), rec.destination_type.as_str())
            })
            .is_ok_and(|v| !v.is_empty())
            {
                return Err(Refused("pipeline selects a reserved native destination").into());
            }
        }
        Ok(())
    }

    fn check_proposal_destination(
        route: &Route,
        proposal: &forest_domain::native_route::bootstrap::proposal::Proposal,
        live: serde_json::Value,
        dispatch: Option<&Destination>,
    ) -> anyhow::Result<()> {
        let metadata: HashMap<String, String> =
            serde_json::from_value(live).map_err(|_| Refused("invalid proposal metadata"))?;
        let profile = metadata
            .get(forest_infrastructure::ports::terraform::PROFILE_KEY)
            .and_then(|s| serde_json::from_str::<serde_json::Value>(s).ok());
        if dispatch.is_some_and(|d| d.metadata != metadata)
            || metadata.len() != proposal.inputs.len() + 2
            || !proposal
                .inputs
                .iter()
                .all(|(k, v)| metadata.get(k) == Some(v))
            || metadata.get(destination_selector::RELEASE_PROJECT)
                != Some(&route.project_id.to_string())
            || profile
                != Some(serde_json::json!([{"project_id":route.project_id,
                    "environment":route.environment, "version":"1.13.11"}]))
        {
            return Err(Refused("proposal destination inputs, engine or owner changed").into());
        }
        Ok(())
    }

    async fn native_snapshot(
        conn: &mut PgConnection,
        route: &Route,
        artifact: Uuid,
        annotation: Uuid,
        dispatch: Option<&Destination>,
    ) -> anyhow::Result<serde_json::Value> {
        let authority = native_route::authority(
            conn,
            route.project_id,
            route.destination_id,
            artifact,
            annotation,
        )
        .await?
        .filter(|a| {
            a.organisation == route.organisation
                && a.project == route.project
                && a.environment_id == route.environment_id
                && a.environment == route.environment
                && a.destination == route.destination
                && a.pipeline_id == route.pipeline_id
        })
        .ok_or(Refused(
            "missing or ambiguous native project, annotation, environment, destination or pipeline",
        ))?;
        route.verify_source(
            artifact,
            &authority.reference,
            authority.items.as_ref().ok_or(Refused("no deployment"))?,
        )?;
        let stages: PipelineStages =
            serde_json::from_value(authority.stages).map_err(|_| Refused("invalid pipeline"))?;
        let mut snapshot = route.snapshot(&serde_json::to_value(stages)?)?;
        if let Some(stage) = forest_domain::native_route::intake_stage(&snapshot) {
            let metadata: HashMap<String, String> = serde_json::from_value(authority.metadata)
                .map_err(|_| Refused("invalid native preview metadata"))?;
            crate::secret_refs::validate_preview_metadata(&metadata)
                .map_err(|_| Refused("invalid native preview metadata"))?;
            if dispatch.is_some_and(|d| d.metadata != metadata) {
                return Err(Refused("native preview metadata changed during dispatch").into());
            }
            let until = route.intake_clearance(chrono::Utc::now())?;
            let stage = stage.to_owned();
            let plan = &mut snapshot[stage];
            plan["native_cleared_until"] = serde_json::to_value(until)?;
            plan["native_authority"] = serde_json::Value::String(authority.fingerprint);
            plan["native_destination"] = serde_json::to_value(route.destination_id)?;
            plan["native_destination_name"] = serde_json::Value::String(authority.destination);
            plan["native_organisation"] = serde_json::Value::String(authority.organisation);
        } else if let Some(proposal) = route.proposal() {
            Self::check_proposal_destination(route, proposal, authority.metadata, dispatch)?;
            native_route::require_parity(conn, route, proposal).await?;
            snapshot[format!("plan-{}", route.destination)]["native_authority"] =
                serde_json::Value::String(authority.fingerprint);
        } else if authority
            .metadata
            .get(forest_infrastructure::ports::terraform::reader::KEY)
            .is_some()
        {
            return Err(Refused("native purpose no longer matches destination").into());
        }
        Ok(snapshot)
    }

    pub(crate) async fn check_proposal(
        conn: &mut PgConnection,
        route: &Route,
        release: &ReleaseItem,
        job: &crate::services::release_jobs::JobScope,
        mode: &str,
        expected_report: Option<&str>,
    ) -> anyhow::Result<()> {
        job.check_leased(conn).await?;
        lock_intake_scope(conn, release.project_id, release.artifact).await?;
        let (annotation, frozen, states) = native_route::proposal_authority(
            conn,
            release.id,
            release.release_intent_id,
            route,
            &job.job_id,
            mode,
            expected_report,
        )
        .await?;
        let current =
            Self::native_snapshot(conn, route, release.artifact, annotation, None).await?;
        if frozen != current {
            return Err(Refused("proposal binding changed").into());
        }
        let stage = format!("{mode}-{}", route.destination);
        route.check_dispatch(mode, Some(&stage), &states, release.id)?;
        Ok(())
    }

    pub(crate) async fn dispatch_branch(
        &self,
        release: &crate::services::release_event_store::ReleaseState,
        dest: Option<&Destination>,
    ) -> anyhow::Result<Option<String>> {
        if let Some(bound) =
            github_source::execution(&self.db, release.release_id, release.artifact_id).await?
        {
            if !dest.is_some_and(|d| {
                d.metadata == bound.inputs
                    && d.name == bound.deployment.destination
                    && d.environment == bound.deployment.environment
                    && d.destination_type.qualified() == "forest/terraform@1"
            }) {
                return Err(Refused("GitHub destination changed before dispatch").into());
            }
            return Ok(Some(bound.deployment.branch));
        }
        let job = native_route::dispatch(&self.db, release.release_id).await?;
        reject_proposal_alias(
            &mut *self.db.acquire().await?,
            release.artifact_id,
            job.annotation_id,
        )
        .await?;
        let preview = dest.is_some_and(|d| {
            d.metadata
                .contains_key(forest_infrastructure::ports::terraform::reader::KEY)
        });
        let Some(route) = self.routes.dispatch_route(QueuedTarget {
            project_id: release.project_id,
            organisation: &job.organisation,
            project: &job.project,
            destination_id: release.destination_id,
            destination: dest.map(|d| d.name.as_str()),
            environment: dest.map_or("", |d| d.environment.as_str()),
            terraform: dest.is_some_and(|d| {
                d.organisation == job.organisation
                    && d.destination_type.organisation == "forest"
                    && d.destination_type.name == "terraform"
                    && d.destination_type.version == 1
            }),
            active: job.active,
            receipted: job.stages.is_some(),
        })?
        else {
            if preview {
                return Err(Refused("preview requires an attested intake route").into());
            }
            return Ok(job.branch);
        };
        if preview != route.intake().is_some() {
            return Err(Refused("native purpose no longer matches destination").into());
        }
        route.check_dispatch(
            &release.mode,
            job.stage.as_deref(),
            job.states
                .as_ref()
                .ok_or(Refused("missing native receipt"))?,
            release.release_id,
        )?;
        let mut current = Self::native_snapshot(
            &mut *self.db.acquire().await?,
            route,
            release.artifact_id,
            job.annotation_id,
            dest,
        )
        .await?;
        let pins = self
            .artifacts
            .verified_copy_pins(release.artifact_id, route)
            .await?;
        pin_stored_files(&mut current, pins);
        if job.stages.as_ref() != Some(&current) {
            return Err(Refused("native binding changed since admission").into());
        }
        Ok(job.branch)
    }

    async fn destination_candidates(
        &self,
        organisation: &str,
        project_id: Uuid,
        destinations: &[String],
        environments: &[String],
    ) -> anyhow::Result<Vec<DestinationRec>> {
        let by_name = !destinations.is_empty();
        sqlx::query_as!(
            DestinationRec,
            r#"
            SELECT DISTINCT d.id, d.name, d.environment,
                   d.type_organisation || '/' || d.type_name || '@' || d.type_version
                       AS "destination_type!"
            FROM destinations d
            LEFT JOIN environments e ON d.environment_id = e.id
            WHERE d.organisation = $3
              AND (NOT (d.metadata ? 'forest_release_project_id')
                   OR d.metadata->>'forest_release_project_id' = $5::uuid::text)
              AND CASE WHEN $4::bool
                       THEN d.name = ANY($1)
                       ELSE e.name = ANY($2)
                  END
            "#,
            destinations,
            environments,
            organisation,
            by_name,
            project_id,
        )
        .fetch_all(&self.db)
        .await
        .context("resolve destinations")
    }

    async fn resolve_destinations(
        &self,
        organisation: &str,
        project_id: Uuid,
        destinations: &[String],
        environments: &[String],
        declared: &[forest_domain::direct_route::DeploymentItem],
    ) -> anyhow::Result<Vec<DestinationRec>> {
        use forest_domain::direct_route::{DirectRouteError, Target, select_direct};

        let candidates = self
            .destination_candidates(organisation, project_id, destinations, environments)
            .await?;
        select_direct(
            candidates,
            destinations,
            declared,
            |candidate| Target {
                environment: &candidate.environment,
                name: &candidate.name,
                kind: &candidate.destination_type,
            },
            destination_selector::log_selection,
        )
        .map_err(|error| -> anyhow::Error {
            match error {
                DirectRouteError::MissingNamed(missing) => NotFound(format!(
                    "no destination named {} in organisation {organisation}",
                    missing.join(", ")
                ))
                .into(),
                DirectRouteError::NoCandidates => NotFound(format!(
                    "found no destinations in organisation {organisation} for requested environment"
                ))
                .into(),
                DirectRouteError::NoDeclaredMatch(message) => NotFound(message).into(),
            }
        })
    }

    pub async fn release_failed(
        &self,
        artifact_id: &ArtifactID,
        destinations: Vec<String>,
        environments: Vec<String>,
        actor: &Actor,
        event_store: &crate::services::release_event_store::ReleaseEventStore,
        error_message: &str,
    ) -> anyhow::Result<CreatedReleaseIntent> {
        let (annotation_id, project_id) =
            native_route::releasable_annotation(&self.db, *artifact_id)
                .await?
                .ok_or(Refused(
                    "missing annotation or already consumed intake artifact",
                ))?;

        let (organisation, project) = self.get_project_context(&project_id).await?;
        if self.routes.enrolled(project_id, &organisation, &project) {
            return Err(Refused("direct failure reports cannot create native intents").into());
        }
        if forest_persistence::repositories::pr_preview::annotation_preview_metadata(
            &self.db,
            annotation_id,
        )
        .await?
        .is_some_and(|m| m.contains_key(forest_domain::pr_preview::MARKER_KEY))
        {
            return Err(Refused("proposed releases cannot create direct intents").into());
        }

        let declared = destination_selector::recorded_declaration(&self.db, artifact_id)
            .await
            .unwrap_or_default()
            .unwrap_or_default();

        let destination_recs = self
            .resolve_destinations(
                &organisation,
                project_id,
                &destinations,
                &environments,
                &declared,
            )
            .await?;
        self.reject_reserved(&organisation, &destination_recs)
            .await?;

        let actor_id = actor.actor_id();
        let actor_type = actor.actor_type();

        let mut scope = event_store.events.begin_transaction().await?;
        native_route::guard_upload(scope.tx(), *artifact_id, project_id, None).await?;
        reject_proposal_alias(scope.tx(), *artifact_id, annotation_id).await?;
        let release_intent = sqlx::query!(
            "
            INSERT INTO release_intents (
                artifact,
                annotation_id,
                project_id,
                actor_id,
                actor_type
            ) VALUES (
                $1,
                $2,
                $3,
                $4,
                $5
            )
            RETURNING id
            ",
            artifact_id,
            annotation_id,
            project_id,
            actor_id,
            actor_type,
        )
        .fetch_one(&mut **scope.tx())
        .await
        .context("create release_intent for failed release")?;
        crate::persistence::repositories::release_intent_display_capture::capture(
            &mut scope,
            &[release_intent.id],
        )
        .await?;
        scope.commit().await?;

        let mut created_releases = Vec::new();

        for dest in &destination_recs {
            use crate::services::release_event_store::CreateReleaseParams;

            let release_id = event_store
                .create_failed_release(
                    CreateReleaseParams {
                        release_intent_id: release_intent.id,
                        project_id,
                        destination_id: dest.id,
                        artifact_id: *artifact_id,
                        actor: actor.clone(),
                        force: false,
                        stage_id: None,
                        validation_only: false,
                    },
                    error_message,
                )
                .await
                .context(anyhow::anyhow!(
                    "create failed release: {} to {}",
                    artifact_id,
                    dest.id
                ))?;

            created_releases.push(CreatedRelease {
                release_id,
                destination: dest.name.clone(),
                environment: dest.environment.clone(),
                destination_id: dest.id,
            });
        }

        event_store
            .try_finalize_direct_intent(&release_intent.id)
            .await;

        Ok(CreatedReleaseIntent {
            release_intent_id: release_intent.id,
            releases: created_releases,
            organisation,
            project,
            activated_stages: Vec::new(),
        })
    }

    #[allow(clippy::too_many_arguments)]
    async fn release_with_pipeline(
        &self,
        artifact_id: &ArtifactID,
        annotation_id: &Uuid,
        project_id: &Uuid,
        organisation: &str,
        project: &str,
        actor: &Actor,
        event_store: &crate::services::release_event_store::ReleaseEventStore,
        selection: PipelineSelection<'_>,
    ) -> anyhow::Result<CreatedReleaseIntent> {
        let mut scope = event_store.events.begin_transaction().await?;
        let guarded = !matches!(selection, PipelineSelection::Ordinary(..));
        let (stages_json, stage_states) = match selection {
            PipelineSelection::GitHub(environment) => {
                lock_intake_scope(scope.tx(), *project_id, *artifact_id).await?;
                let bound =
                    github_source::load(scope.tx(), *project_id, *artifact_id, *annotation_id)
                        .await?;
                if bound.deployment.environment != environment
                    || github_source::started(scope.tx(), *annotation_id).await?
                {
                    return Err(Refused("wrong GitHub environment or duplicate revision").into());
                }
                let stages = PipelineStages::deserialize(&bound.snapshot)?;
                (bound.snapshot, init_stage_states(&stages))
            }
            PipelineSelection::Native(route, pins) => {
                if route.intake().is_some() || route.proposal().is_some() {
                    lock_intake_scope(scope.tx(), *project_id, *artifact_id).await?;
                }
                let mut snapshot =
                    Self::native_snapshot(scope.tx(), route, *artifact_id, *annotation_id, None)
                        .await?;
                pin_stored_files(&mut snapshot, pins);
                let stages =
                    PipelineStages::deserialize(&snapshot).context("parse pipeline stages")?;
                (snapshot, init_stage_states(&stages))
            }
            PipelineSelection::Ordinary(stages) => {
                (serde_json::to_value(&stages)?, init_stage_states(&stages))
            }
        };
        let stage_states_json = serde_json::to_value(&stage_states)?;

        let actor_id = actor.actor_id();
        let actor_type = actor.actor_type();

        native_route::guard_upload(
            scope.tx(),
            *artifact_id,
            *project_id,
            Some(&stages_json).filter(|_| guarded),
        )
        .await?;
        reject_proposal_alias(scope.tx(), *artifact_id, *annotation_id).await?;
        let release_intent = sqlx::query!(
            "INSERT INTO release_intents (
                artifact, annotation_id, project_id,
                actor_id, actor_type, stages, stage_states
            ) VALUES ($1, $2, $3, $4, $5, $6, $7)
            ON CONFLICT (artifact) WHERE status = 'ACTIVE' AND stages IS NOT NULL
            DO UPDATE SET updated = now()
            RETURNING id",
            artifact_id,
            annotation_id,
            project_id,
            actor_id,
            actor_type,
            stages_json,
            stage_states_json,
        )
        .fetch_one(&mut **scope.tx())
        .await
        .context("create pipeline release_intent")?;
        if guarded
            && !native_route::same_intent(
                scope.tx(),
                release_intent.id,
                *annotation_id,
                *project_id,
                &stages_json,
            )
            .await?
        {
            return Err(Refused("another active intent has a different native binding").into());
        }
        crate::persistence::repositories::release_intent_display_capture::capture(
            &mut scope,
            &[release_intent.id],
        )
        .await?;
        scope.commit().await?;

        tracing::info!(
            release_intent_id = %release_intent.id,
            "pipeline: created intent with all stages PENDING, coordinator will activate"
        );

        Ok(CreatedReleaseIntent {
            release_intent_id: release_intent.id,
            releases: Vec::new(),
            organisation: organisation.to_string(),
            project: project.to_string(),
            activated_stages: Vec::new(),
        })
    }

    pub async fn get_release_status_by_intent(
        &self,
        release_intent_id: &Uuid,
    ) -> anyhow::Result<Vec<ReleaseStatusInfo>> {
        let records = sqlx::query!(
            r#"
                SELECT
                    rs.release_id as release_id,
                    rs.release_intent_id,
                    rs.destination_id,
                    rs.status,
                    rs.stage_id,
                    rs.queued_at,
                    d.name as destination
                FROM release_states rs
                JOIN destinations d ON rs.destination_id = d.id
                WHERE rs.release_intent_id = $1
            "#,
            release_intent_id
        )
        .fetch_all(&self.db)
        .await
        .context("get_release_status_by_intent")?;

        records
            .into_iter()
            .map(|record| {
                let status: ReleaseStatus = record
                    .status
                    .parse()
                    .map_err(|e| anyhow::anyhow!("{}", e))?;

                Ok(ReleaseStatusInfo {
                    release_id: record.release_id,
                    release_intent_id: record.release_intent_id,
                    destination_id: record.destination_id,
                    destination: record.destination,
                    status,
                    stage_id: record.stage_id,
                    queued_at: record.queued_at,
                })
            })
            .collect()
    }

    pub async fn get_release_annotation_by_slug(
        &self,
        slug: &str,
    ) -> anyhow::Result<ReleaseAnnotation> {
        let rec = sqlx::query!(
            "
                SELECT
                    a.id,
                    a.artifact_id,
                    a.slug,
                    a.metadata,
                    a.source,
                    a.context,
                    a.ref,
                    a.project_id,
                    a.created,
                    p.organisation as organisation,
                    p.project as project
                FROM annotations a
                JOIN projects p ON a.project_id = p.id
                WHERE
                    slug = $1
            ",
            slug
        )
        .fetch_optional(&self.db)
        .await
        .context("get annotation (db)")?;

        let Some(rec) = rec else {
            return Err(NotFound(format!("no release has the slug '{slug}'")).into());
        };

        Ok(ReleaseAnnotation {
            id: rec.id,
            artifact_id: rec.artifact_id,
            slug: rec.slug,
            metadata: serde_json::from_value(rec.metadata).context("metadata")?,
            source: serde_json::from_value(rec.source).context("source")?,
            context: serde_json::from_value(rec.context).context("context")?,
            reference: serde_json::from_value(rec.r#ref).context("ref")?,
            project: Project {
                organisation: rec.organisation,
                project: rec.project,
            },
            destinations: Vec::new(),
            created_at: rec.created,
        })
    }

    pub async fn get_release_annotation_by_project(
        &self,
        organisation: &str,
        project: &str,
    ) -> anyhow::Result<Vec<ReleaseAnnotation>> {
        let recs = sqlx::query!(
            r#"
                SELECT
                    a.id                 as id,
                    a.artifact_id        as artifact_id,
                    a.slug               as slug,
                    a.metadata           as metadata,
                    a.source             as source,
                    a.context            as context,
                    a.ref                as ref,
                    a.project_id         as project_id,
                    a.created            as created,
                    p.organisation       as organisation,
                    p.project            as project
                FROM annotations a
                JOIN projects p ON a.project_id = p.id
                WHERE
                        p.organisation = $1
                    AND p.project = $2
                ORDER BY a.created DESC, a.id
            "#,
            organisation,
            project
        )
        .fetch_all(&self.db)
        .await
        .context("get annotations (db)")?;

        let artifact_ids: Vec<Uuid> = recs.iter().map(|r| r.artifact_id).collect();

        let dest_rows = sqlx::query!(
            r#"SELECT DISTINCT
                rs.artifact_id as "artifact_id!",
                d.name as "name!",
                d.environment as "environment!",
                d.type_organisation as "type_organisation!",
                d.type_name as "type_name!",
                d.type_version as "type_version!",
                rs.status as "status!"
            FROM release_states rs
            JOIN destinations d ON rs.destination_id = d.id
            WHERE rs.artifact_id = ANY($1)
              AND rs.mode = 'deploy'
            ORDER BY rs.artifact_id, d.name"#,
            &artifact_ids,
        )
        .fetch_all(&self.db)
        .await
        .context("get destinations for annotations")?;

        let mut destinations_by_artifact: HashMap<Uuid, Vec<ReleaseDestination>> = HashMap::new();
        for d in dest_rows {
            destinations_by_artifact
                .entry(d.artifact_id)
                .or_default()
                .push(ReleaseDestination {
                    name: d.name,
                    environment: d.environment,
                    type_organisation: d.type_organisation,
                    type_name: d.type_name,
                    type_version: d.type_version,
                    status: d.status,
                });
        }

        let mut annotations: Vec<ReleaseAnnotation> = Vec::new();

        for rec in recs {
            let destinations = destinations_by_artifact
                .get(&rec.artifact_id)
                .cloned()
                .unwrap_or_default();

            let annotation = ReleaseAnnotation {
                id: rec.id,
                artifact_id: rec.artifact_id,
                slug: rec.slug,
                metadata: serde_json::from_value(rec.metadata).context("metadata")?,
                source: serde_json::from_value(rec.source).context("source")?,
                context: serde_json::from_value(rec.context).context("context")?,
                reference: serde_json::from_value(rec.r#ref).context("ref")?,
                project: Project {
                    organisation: rec.organisation,
                    project: rec.project,
                },
                destinations,
                created_at: rec.created,
            };

            annotations.push(annotation);
        }

        Ok(annotations)
    }

    pub async fn get_organisations(&self) -> anyhow::Result<Vec<OrganisationName>> {
        let recs = sqlx::query!(
            "
                SELECT DISTINCT organisation FROM projects;
            "
        )
        .fetch_all(&self.db)
        .await
        .context("get organisations (db)")?;

        Ok(recs.into_iter().map(|r| r.organisation.into()).collect())
    }

    pub async fn get_projects_by_organisation(
        &self,
        organisation: &OrganisationName,
    ) -> anyhow::Result<Vec<ProjectName>> {
        let recs = sqlx::query!(
            "
                SELECT project
                FROM projects
                WHERE organisation = $1;
            ",
            organisation.as_str(),
        )
        .fetch_all(&self.db)
        .await
        .context("get projects (db)")?;

        Ok(recs.into_iter().map(|r| r.project.into()).collect())
    }

    pub async fn create_project(&self, organisation: &str, project: &str) -> anyhow::Result<Uuid> {
        let rec = sqlx::query!(
            "
            INSERT INTO projects (organisation, project)
            VALUES ($1, $2)
            ON CONFLICT (organisation, project) DO UPDATE SET organisation = $1
            RETURNING id
            ",
            organisation,
            project
        )
        .fetch_one(&self.db)
        .await
        .context("create project")?;

        Ok(rec.id)
    }

    pub async fn get_project(
        &self,
        organisation: &str,
        project: &str,
    ) -> anyhow::Result<Option<ProjectRecord>> {
        let rec = sqlx::query!(
            r#"SELECT id, organisation, project, readme, description,
                      metadata as "metadata: sqlx::types::Json<ProjectMetadata>",
                      created, updated
               FROM projects
               WHERE organisation = $1 AND project = $2"#,
            organisation,
            project,
        )
        .fetch_optional(&self.db)
        .await
        .context("get project")?;

        Ok(rec.map(|r| ProjectRecord {
            id: r.id,
            organisation: r.organisation,
            project: r.project,
            readme: r.readme,
            description: r.description,
            metadata: r.metadata.0,
        }))
    }

    pub async fn get_project_id(&self, organisation: &str, project: &str) -> anyhow::Result<Uuid> {
        let rec = sqlx::query!(
            "SELECT id FROM projects WHERE organisation = $1 AND project = $2",
            organisation,
            project
        )
        .fetch_optional(&self.db)
        .await
        .context("get project id (db)")?
        .ok_or_else(|| NotFound(format!("project not found: {organisation}/{project}")))?;

        Ok(rec.id)
    }

    pub async fn get_project_context(&self, project_id: &Uuid) -> anyhow::Result<(String, String)> {
        let rec = sqlx::query!(
            "SELECT organisation, project FROM projects WHERE id = $1",
            project_id
        )
        .fetch_one(&self.db)
        .await
        .context("get project context")?;

        Ok((rec.organisation, rec.project))
    }

    pub async fn get_project_id_from_artifact(&self, artifact_id: &Uuid) -> anyhow::Result<Uuid> {
        let rec = sqlx::query_scalar!(
            r#"SELECT project_id as "project_id!" FROM annotations WHERE artifact_id = $1"#,
            artifact_id
        )
        .fetch_one(&self.db)
        .await
        .context("get project from artifact")?;

        Ok(rec)
    }

    pub async fn get_annotation_context(
        &self,
        artifact_id: &Uuid,
    ) -> anyhow::Result<AnnotationContext> {
        let rec = sqlx::query!(
            r#"
            SELECT slug, source, context, ref, metadata, actor_type
            FROM annotations
            WHERE artifact_id = $1
            "#,
            artifact_id,
        )
        .fetch_one(&self.db)
        .await
        .context("get annotation context")?;

        let source: Source = serde_json::from_value(rec.source).unwrap_or(Source {
            username: None,
            email: None,
            user_id: None,
            source_type: None,
            run_url: None,
        });
        let context: ArtifactContext =
            serde_json::from_value(rec.context).unwrap_or(ArtifactContext {
                title: String::new(),
                description: None,
                web: None,
                pr: None,
            });
        let reference: Reference = serde_json::from_value(rec.r#ref).unwrap_or(Reference {
            commit_sha: String::new(),
            commit_branch: None,
            commit_message: None,
            version: None,
            repo_url: None,
        });

        let metadata: HashMap<String, String> =
            serde_json::from_value(rec.metadata).unwrap_or_default();

        Ok(AnnotationContext {
            slug: rec.slug,
            source,
            context,
            reference,
            metadata,
            actor_type: rec.actor_type,
        })
    }

    pub async fn get_releases_by_actor(
        &self,
        actor_id: &Uuid,
        actor_type: &str,
        limit: i64,
        offset: i64,
    ) -> anyhow::Result<Vec<ReleaseIntentSummary>> {
        let fetch_limit = limit + 1;

        let recs = sqlx::query!(
            r#"
            SELECT
                ri.id as release_intent_id,
                ri.artifact as artifact_id,
                ri.created as created_at,
                p.organisation,
                p.project,
                d.name as "destination_name?",
                d.environment as "destination_env?",
                r.status as "status?"
            FROM release_intents ri
            JOIN projects p ON ri.project_id = p.id
            LEFT JOIN release_states r ON r.release_intent_id = ri.id
            LEFT JOIN destinations d ON r.destination_id = d.id
            WHERE ri.actor_id = $1 AND ri.actor_type = $2
            ORDER BY ri.created DESC
            LIMIT $3 OFFSET $4
            "#,
            actor_id,
            actor_type,
            fetch_limit,
            offset,
        )
        .fetch_all(&self.db)
        .await
        .context("get_releases_by_actor")?;

        let mut map: indexmap::IndexMap<Uuid, ReleaseIntentSummary> = indexmap::IndexMap::new();

        for rec in recs {
            let dest = match (rec.destination_name, rec.destination_env, rec.status) {
                (Some(name), Some(env), Some(status)) => Some(ReleaseDestinationStatus {
                    destination: name,
                    environment: env,
                    status,
                }),
                _ => None,
            };

            if let Some(entry) = map.get_mut(&rec.release_intent_id) {
                if let Some(d) = dest {
                    entry.destinations.push(d);
                }
            } else {
                let mut destinations = Vec::new();
                if let Some(d) = dest {
                    destinations.push(d);
                }
                map.insert(
                    rec.release_intent_id,
                    ReleaseIntentSummary {
                        release_intent_id: rec.release_intent_id,
                        artifact_id: rec.artifact_id,
                        project: Project {
                            organisation: rec.organisation,
                            project: rec.project,
                        },
                        destinations,
                        created_at: rec.created_at,
                    },
                );
            }
        }

        let mut results: Vec<ReleaseIntentSummary> = map.into_values().collect();
        results.truncate(limit as usize);
        Ok(results)
    }

    pub async fn get_destinations(&self, organisation: &str) -> anyhow::Result<Vec<Destination>> {
        let recs = sqlx::query!(
            "
                SELECT
                    id,
                    organisation,
                    name,
                    metadata,
                    sensitive_keys,
                    environment,
                    type_organisation,
                    type_name,
                    type_version
                FROM destinations
                WHERE organisation = $1
            ",
            organisation,
        )
        .fetch_all(&self.db)
        .await
        .context("get destinations (db)")?;

        recs.into_iter()
            .map(|r| {
                Ok(Destination::new(
                    &r.organisation.to_string(),
                    &r.name,
                    &r.environment,
                    serde_json::from_value(r.metadata).context("parse metadata")?,
                    forest_models::DestinationType {
                        organisation: r.type_organisation,
                        name: r.type_name,
                        version: r.type_version as usize,
                        description: String::new(),
                        fields: vec![],
                    },
                )
                .with_sensitive_keys(
                    serde_json::from_value(r.sensitive_keys).context("parse sensitive_keys")?,
                ))
            })
            .collect::<anyhow::Result<Vec<_>>>()
    }
}

pub trait ReleaseRegistryState {
    fn release_registry(&self) -> ReleaseRegistry;
}

impl ReleaseRegistryState for State {
    fn release_registry(&self) -> ReleaseRegistry {
        ReleaseRegistry {
            db: self.db.clone(),
            routes: self.config.native_routes.clone(),
            artifacts: self.artifact_staging_registry(),
        }
    }
}

#[derive(Serialize, Deserialize)]
pub struct Source {
    pub username: Option<String>,
    pub email: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_url: Option<String>,
}

#[derive(Serialize, Deserialize)]
pub struct ArtifactContext {
    pub title: String,
    pub description: Option<String>,
    pub web: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr: Option<String>,
}

#[derive(Serialize, Deserialize)]
pub struct Reference {
    pub commit_sha: String,
    pub commit_branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit_message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_url: Option<String>,
}

pub struct Project {
    pub organisation: String,
    pub project: String,
}

pub struct ReleaseAnnotation {
    pub id: Uuid,
    pub artifact_id: Uuid,
    pub slug: String,
    pub metadata: HashMap<String, String>,
    pub source: Source,
    pub context: ArtifactContext,
    pub reference: Reference,
    pub project: Project,
    pub destinations: Vec<ReleaseDestination>,
    pub created_at: chrono::DateTime<chrono::Utc>,
}

#[derive(Clone)]
pub struct ReleaseDestination {
    pub name: String,
    pub environment: String,
    pub type_organisation: String,
    pub type_name: String,
    pub type_version: i32,
    pub status: String,
}

pub struct DestinationRec {
    pub id: Uuid,
    pub name: String,
    pub environment: String,
    pub destination_type: String,
}

#[derive(Clone)]
pub struct ReleaseItem {
    pub id: Uuid,
    pub release_intent_id: Uuid,
    pub artifact: Uuid,
    pub project_id: Uuid,
    pub destination_id: Uuid,
    pub status: String,
    pub project: String,
}

pub struct ReleaseStatusInfo {
    pub release_id: Uuid,
    pub release_intent_id: Uuid,
    pub destination_id: Uuid,
    pub destination: String,
    pub status: ReleaseStatus,
    pub stage_id: Option<String>,
    pub queued_at: chrono::DateTime<chrono::Utc>,
}

pub struct CreatedReleaseIntent {
    pub release_intent_id: Uuid,
    pub releases: Vec<CreatedRelease>,
    pub organisation: String,
    pub project: String,
    pub activated_stages: Vec<ActivatedStage>,
}

pub struct ActivatedStage {
    pub stage_id: String,
    pub stage_type: StageType,
}

pub struct CreatedRelease {
    pub release_id: Uuid,
    pub destination: String,
    pub environment: String,
    pub destination_id: Uuid,
}

pub struct ReleaseIntentSummary {
    pub release_intent_id: Uuid,
    pub artifact_id: Uuid,
    pub project: Project,
    pub destinations: Vec<ReleaseDestinationStatus>,
    pub created_at: chrono::DateTime<chrono::Utc>,
}

pub struct ReleaseDestinationStatus {
    pub destination: String,
    pub environment: String,
    pub status: String,
}

pub struct AnnotationContext {
    pub slug: String,
    pub source: Source,
    pub context: ArtifactContext,
    pub reference: Reference,
    pub metadata: HashMap<String, String>,
    pub actor_type: Option<String>,
}

impl AnnotationContext {
    pub fn personal_recipient(&self) -> Option<String> {
        crate::services::release_owner::personal_recipient_id(
            &self.metadata,
            self.source.user_id.as_deref(),
            self.actor_type.as_deref(),
        )
    }

    pub fn personal_recipient_attribution(&self) -> Option<String> {
        crate::services::release_owner::personal_recipient_attribution(
            &self.metadata,
            self.source.user_id.as_deref(),
            self.actor_type.as_deref(),
        )
    }
}

#[cfg(test)]
mod intake_tests {
    use super::*;
    use serde_json::json;

    #[sqlx::test(migrations = "./migrations")]
    async fn a_proposed_upload_cannot_be_promoted_through_an_alias(
        db: PgPool,
    ) -> anyhow::Result<()> {
        use forest_persistence::repositories::pr_preview::check_annotation;
        let mut tx = db.begin().await?;
        let original = Uuid::now_v7();
        let alias = Uuid::now_v7();
        sqlx::query("INSERT INTO artifacts(id,artifact_id) VALUES ($1,$1),($2,$1)")
            .bind(original)
            .bind(alias)
            .execute(&mut *tx)
            .await?;
        check_annotation(&mut tx, original, true).await?;
        sqlx::query(
            "INSERT INTO annotations(slug,artifact_id,metadata,source,context,project_id,ref)
             VALUES('preview',$1,'{\"forest_pr_preview\":\"hubspot\"}','{}','{}',$2,'{}')",
        )
        .bind(original)
        .bind(Uuid::now_v7())
        .execute(&mut *tx)
        .await?;
        for id in [original, alias] {
            let err = check_annotation(&mut tx, id, false).await.unwrap_err();
            assert!(err.to_string().contains("cannot be reannotated"));
        }
        // Both slugs and a queued alias can predate the upload fence.
        let legacy = Uuid::now_v7();
        let intent: Uuid = sqlx::query_scalar(
            "WITH a AS (
                 INSERT INTO annotations(id,slug,artifact_id,metadata,source,context,project_id,ref)
                 VALUES($1,'legacy',$2,'{}','{}','{}',$3,'{}') RETURNING *
             )
             INSERT INTO release_intents(annotation_id,artifact,project_id)
             SELECT id,artifact_id,project_id FROM a RETURNING id",
        )
        .bind(legacy)
        .bind(alias)
        .bind(Uuid::now_v7())
        .fetch_one(&mut *tx)
        .await?;
        assert!(reject_proposal_alias(&mut tx, alias, legacy).await.is_err());
        assert!(forest_persistence::repositories::pr_preview::proposed(&mut tx, intent).await?);
        Ok(())
    }

    async fn claimed_intake(db: &PgPool) -> anyhow::Result<(Uuid, Uuid)> {
        let project = Uuid::now_v7();
        let environment = Uuid::now_v7();
        let destination = Uuid::now_v7();
        let pipeline = Uuid::now_v7();
        let artifact = Uuid::now_v7();
        let annotation = Uuid::now_v7();
        let release = Uuid::now_v7();
        let repo = "https://github.com/understory-io/infrastructure-platform";
        let commit = "a".repeat(40);
        let catalog = Catalog::load::<Refused>(
            &serde_json::to_vec(&json!([{
                "organisation":"understory", "project":"infrastructure-platform", "project_id":project,
                "repository":repo, "git_ref":"refs/heads/prod", "environment":"prod",
                "environment_id":environment, "destination":"platform-prod", "destination_id":destination,
                "pipeline_id":pipeline, "approved":{"artifact_id":artifact, "commit":commit,
                    "intake_sha256":"d".repeat(64),
                    "files":{".terraform.lock.hcl":"b".repeat(64),"forest/config.json":"c".repeat(64)}}
            }]))?,
            |_| Ok(chrono::Utc::now() + chrono::Duration::minutes(10)),
        )?;
        let route = catalog.select(project, &["prod".into()], &[], true)?;
        let mut tx = db.begin().await?;
        sqlx::query("INSERT INTO organisations(id,name) VALUES(gen_random_uuid(),'understory')")
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "WITH p AS (
                INSERT INTO projects(id,organisation,project) VALUES($1,'understory','infrastructure-platform')
            ), e AS (
                INSERT INTO environments(id,organisation,name) VALUES($2,'understory','prod')
            ), d AS (
                INSERT INTO destinations(id,name,environment,organisation,type_organisation,type_name,type_version,metadata,environment_id)
                VALUES($3,'platform-prod','prod','understory','forest','terraform',1,$7,$2)
            ), rp AS (
                INSERT INTO release_pipelines(id,project_id,name,stages) VALUES($4,$1,'platform-prod',$8)
            ), ar AS (
                INSERT INTO artifacts(id,artifact_id) VALUES($5,$5)
            )
            INSERT INTO annotations(id,slug,artifact_id,metadata,source,context,project_id,ref,deployment_items)
            VALUES($6,'approved',$5,'{}','{}','{}',$1,$9,$10)",
        )
        .bind(project).bind(environment).bind(destination).bind(pipeline).bind(artifact).bind(annotation)
        .bind(json!({"forest_native_preview":"required","input":"original"}))
        .bind(json!({"plan-platform-prod":{"type":"plan","environment":"prod"}}))
        .bind(json!({"commit_branch":"prod","commit_sha":commit,"repo_url":repo}))
        .bind(json!([{"env":"prod","destination":"^platform-prod$","destination_type":"forest/terraform@1"}]))
        .execute(&mut *tx).await?;
        // Identical signed-off source and live metadata, without the
        // independently loaded evidence. No deployer-supplied route can
        // carry the process-local clearance through serialization.
        let ordinary: Route = serde_json::from_value(serde_json::to_value(route)?)?;
        let denied =
            ReleaseRegistry::native_snapshot(&mut tx, &ordinary, artifact, annotation, None)
                .await
                .unwrap_err();
        assert!(
            denied.to_string().contains("independent intake clearance"),
            "{denied}"
        );
        let stages =
            ReleaseRegistry::native_snapshot(&mut tx, route, artifact, annotation, None).await?;
        sqlx::query(
            "WITH i AS (
                INSERT INTO release_intents(artifact,annotation_id,project_id,stages,stage_states)
                VALUES($1,$2,$3,$4,$5) RETURNING id
            ), r AS (
                INSERT INTO release_states(release_id,release_intent_id,project_id,destination_id,artifact_id,status,mode,stage_id)
                SELECT $6,id,$3,$7,$1,'RUNNING','plan','plan-platform-prod' FROM i RETURNING release_id
            )
            INSERT INTO release_jobs(id,organisation,release_state_id,attempt,destination_id,kind,state,fence,leased_until,stream_version)
            SELECT $8,'understory',release_id,1,$7,'plan','claimed',1,now()+interval '1 minute',1 FROM r",
        )
        .bind(artifact).bind(annotation).bind(project).bind(stages)
        .bind(json!({"plan-platform-prod":{"status":"ACTIVE","release_ids":[release]}}))
        .bind(release).bind(destination).bind(format!("{release}:1"))
        .execute(&mut *tx).await?;
        tx.commit().await?;
        Ok((release, artifact))
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn a_claim_does_not_freeze_live_preview_permission(db: PgPool) -> anyhow::Result<()> {
        let (release, _) = claimed_intake(&db).await?;
        for status in ["RUNNING", "SUCCEEDED"] {
            sqlx::query("UPDATE release_states SET status=$1")
                .bind(status)
                .execute(&db)
                .await?;
            let mut tx = db.begin().await?;
            check_live_intake(&mut tx, release).await?;
            tx.rollback().await?;
            for change in [
                "UPDATE destinations SET metadata='{}'",
                "UPDATE destinations SET metadata=metadata || '{\"input\":\"changed\"}'",
                "UPDATE destinations SET type_version=2",
                "UPDATE annotations SET ref=ref || '{\"commit_branch\":\"dev\"}'",
                "UPDATE release_pipelines SET enabled=false",
                "UPDATE release_pipelines SET id=gen_random_uuid()",
                "UPDATE release_pipelines SET stages='{}'",
                "INSERT INTO release_pipelines(project_id,name,stages) SELECT project_id,'second',stages FROM release_pipelines",
                "UPDATE release_intents SET stages=stages #- '{plan-platform-prod,native_authority}'",
                "UPDATE release_intents SET stages=stages #- '{plan-platform-prod,native_cleared_until}'",
                "UPDATE release_intents SET stages=jsonb_set(stages,'{plan-platform-prod,native_cleared_until}',to_jsonb(clock_timestamp()))",
            ] {
                let mut tx = db.begin().await?;
                sqlx::query(change).execute(&mut *tx).await?;
                let denied = check_live_intake(&mut tx, release).await.unwrap_err();
                assert!(denied.is::<Refused>(), "{status}: {change}: {denied:#}");
                tx.rollback().await?;
            }
        }
        Ok(())
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn a_pending_disable_or_cross_project_annotation_wins_before_handoff(
        db: PgPool,
    ) -> anyhow::Result<()> {
        let (release, artifact) = claimed_intake(&db).await?;
        for reannotate in [false, true] {
            let mut writer = db.begin().await?;
            if reannotate {
                lock_for_annotation(&mut writer, artifact).await?;
                sqlx::query(
                    "WITH other AS (
                        INSERT INTO projects(organisation,project) VALUES('understory','other') RETURNING id
                    )
                    INSERT INTO annotations(slug,artifact_id,metadata,source,context,project_id,ref)
                    SELECT 'second',$1,'{}','{}','{}',id,'{}' FROM other",
                ).bind(artifact).execute(&mut *writer).await?;
            } else {
                sqlx::query("UPDATE release_pipelines SET enabled=false")
                    .execute(&mut *writer)
                    .await?;
            }

            // Commit only once the check has actually reached our lock. A
            // stale NOT EXISTS evaluated in that same statement would miss
            // the competing annotation even after the writer commits.
            let mut worker = db.begin().await?;
            let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
                .fetch_one(&mut *worker)
                .await?;
            let denied = {
                let check = check_live_intake(&mut worker, release);
                tokio::pin!(check);
                let blocked = async {
                    while !sqlx::query_scalar::<_, bool>(
                        "SELECT pg_backend_pid()=ANY(pg_blocking_pids($1))",
                    )
                    .bind(pid)
                    .fetch_one(&mut *writer)
                    .await?
                    {
                        tokio::task::yield_now().await;
                    }
                    Ok::<_, sqlx::Error>(())
                };
                tokio::select! {
                    early = &mut check => anyhow::bail!("authority check bypassed pending revocation: {early:?}"),
                    result = tokio::time::timeout(std::time::Duration::from_secs(5), blocked) => result??,
                }
                writer.commit().await?;
                check.await.unwrap_err()
            };
            assert!(denied.is::<Refused>(), "{denied:#}");
            worker.rollback().await?;
            if !reannotate {
                sqlx::query("UPDATE release_pipelines SET enabled=true")
                    .execute(&db)
                    .await?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod project_metadata_tests {
    use super::*;

    #[test]
    fn is_empty_when_all_fields_blank() {
        let m = ProjectMetadata::default();
        assert!(m.is_empty());
    }

    #[test]
    fn is_empty_false_for_any_populated_field() {
        let mut m = ProjectMetadata::default();
        m.domain = "payments".into();
        assert!(!m.is_empty());
    }

    #[test]
    fn validate_metadata_accepts_empty() {
        ProjectMetadata::default().validate().unwrap();
    }

    #[test]
    fn validate_metadata_accepts_well_formed_fields() {
        let m = ProjectMetadata {
            git_url: "https://github.com/org/repo".into(),
            homepage: "https://example.com".into(),
            docs_url: "https://docs.example.com".into(),
            support_url: "https://example.slack.com/channels/forest".into(),
            domain: "payments".into(),
            owner: "platform-team".into(),
            tags: vec!["backend".into()],
        };
        m.validate().unwrap();
    }

    #[test]
    fn validate_metadata_does_not_check_url_wellformedness() {
        let m = ProjectMetadata {
            git_url: "not a url".into(),
            ..Default::default()
        };
        m.validate().unwrap();
    }

    #[test]
    fn validate_metadata_rejects_oversized_url() {
        let m = ProjectMetadata {
            git_url: "x".repeat(513),
            ..Default::default()
        };
        let err = m.validate().unwrap_err().to_string();
        assert!(err.contains("git_url"), "{err}");
        assert!(err.contains("exceeds"), "{err}");
    }

    #[test]
    fn validate_metadata_rejects_oversized_text_field() {
        let m = ProjectMetadata {
            owner: "x".repeat(257),
            ..Default::default()
        };
        let err = m.validate().unwrap_err().to_string();
        assert!(err.contains("owner"), "{err}");
    }

    #[test]
    fn serde_roundtrip_drops_empty_fields() {
        let m = ProjectMetadata {
            git_url: "https://x".into(),
            ..Default::default()
        };
        let json = serde_json::to_string(&m).unwrap();
        assert_eq!(json, r#"{"git_url":"https://x"}"#);
        let back: ProjectMetadata = serde_json::from_str(&json).unwrap();
        assert_eq!(back, m);
    }
}
