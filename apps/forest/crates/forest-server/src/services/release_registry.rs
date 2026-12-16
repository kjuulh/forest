use std::collections::HashMap;

use crate::repositories::error::DbError;
use anyhow::Context;
use forest_domain::{
    direct_route::{ReleaseRefused, TERRAFORM},
    github_source::{DESTINATION_ID, PREVIEW, PUSH, TARGET},
    pr_preview::MARKER_KEY,
    projects::{ProjectMetadata, ProjectRecord},
    release_pipelines::{PipelineStages, StageType, init_stage_states},
};
use forest_models::{Destination, OrganisationName, ProjectName, ReleaseStatus};
use forest_persistence::repositories::{github_source, pr_preview, release_intents};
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
}

#[derive(Clone, Copy)]
pub enum Routing {
    Explicit(bool),
    Trigger(bool),
}

enum PipelineSelection<'a> {
    GitHub(&'a str),
    Ordinary(PipelineStages),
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
    if pr_preview::conflicting_proposal(conn, artifact, annotation).await? {
        return Err(
            ReleaseRefused("cannot release another annotation of a proposed upload").into(),
        );
    }
    Ok(())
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
        let proposed = metadata.contains_key(MARKER_KEY);
        let source_type = source.source_type.as_deref();
        if trusted != matches!(source_type, Some(PUSH | PREVIEW))
            || proposed != (source_type == Some(PREVIEW))
            || metadata.contains_key(DESTINATION_ID)
            || (trusted
                && !matches!(actor, Actor::ServiceAccount { service_account_id } if service_account_id.is_nil()))
        {
            return Err(ReleaseRefused("invalid GitHub producer or reserved metadata").into());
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
            .ok_or(ReleaseRefused("missing GitHub destination"))?;
            metadata[DESTINATION_ID] = serde_json::json!(id);
            if let Some(previous) =
                github_source::previous(&mut tx, project_id, &metadata, &source, &reference).await?
            {
                tx.commit().await?;
                return self.get_release_annotation_by_slug(&previous).await;
            }
        }
        lock_for_annotation(&mut tx, *artifact_id).await?;
        pr_preview::check_annotation(&mut tx, *artifact_id, trusted).await?;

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
        let (annotation_id, project_id, metadata) =
            release_intents::annotation(&self.db, *artifact_id).await?;
        let (organisation, project) = self.get_project_context(&project_id).await?;
        if validation_only && (!matches!(routing, Routing::Explicit(false)) || force) {
            return Err(ReleaseRefused(
                "validation-only releases must be direct and cannot use force",
            )
            .into());
        }
        if metadata.get(DESTINATION_ID).is_some() {
            let [environment] = environments.as_slice() else {
                return Err(ReleaseRefused("expected one GitHub environment").into());
            };
            if validation_only
                || force
                || !destinations.is_empty()
                || !matches!(routing, Routing::Trigger(true))
                || !matches!(actor, Actor::ServiceAccount { service_account_id } if service_account_id.is_nil())
            {
                return Err(
                    ReleaseRefused("GitHub releases require a signed pipeline trigger").into(),
                );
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
        if metadata.get(MARKER_KEY).is_some() {
            return Err(
                ReleaseRefused("pull request previews require a signed pipeline trigger").into(),
            );
        }

        if matches!(routing, Routing::Explicit(true) | Routing::Trigger(true)) {
            let pipeline = pipeline_registry
                .get_enabled_for_project(&project_id)
                .await
                .context("check for pipeline")?
                .context("no enabled release pipeline found for this project")?;
            let stages: PipelineStages =
                serde_json::from_value(pipeline.stages).context("parse pipeline stages")?;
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
        if validation_only {
            if destination_recs.len() != 1 {
                return Err(ReleaseRefused("validation requires exactly one destination").into());
            }
            if destination_recs[0].destination_type != TERRAFORM {
                return Err(
                    ReleaseRefused("validation requires a forest/terraform@1 destination").into(),
                );
            }
        }

        let actor_id = actor.actor_id();
        let actor_type = actor.actor_type();

        let mut scope = event_store.events.begin_transaction().await?;
        pr_preview::lock_upload(scope.tx(), *artifact_id).await?;
        release_intents::require_replayable(&mut **scope.tx(), *artifact_id).await?;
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

    pub(crate) async fn dispatch_authority(
        &self,
        release: &crate::services::release_event_store::ReleaseState,
        dest: Option<&Destination>,
    ) -> anyhow::Result<(Option<String>, bool)> {
        release_intents::require_replayable(&self.db, release.artifact_id).await?;
        if let Some(bound) =
            github_source::execution(&self.db, release.release_id, release.artifact_id).await?
        {
            if !dest.is_some_and(|d| {
                d.metadata == bound.inputs
                    && d.name == bound.deployment.destination
                    && d.environment == bound.deployment.environment
                    && d.destination_type.qualified() == TERRAFORM
            }) {
                return Err(ReleaseRefused("GitHub destination changed before dispatch").into());
            }
            return Ok((Some(bound.deployment.branch), bound.deployment.proposed));
        }
        let branch = release_intents::ordinary_execution_branch(
            &self.db,
            release.release_id,
            release.artifact_id,
        )
        .await?;
        Ok((branch, false))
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
        let (annotation_id, project_id, metadata) =
            release_intents::annotation(&self.db, *artifact_id).await?;
        let (organisation, project) = self.get_project_context(&project_id).await?;
        if metadata.get(MARKER_KEY).is_some() {
            return Err(ReleaseRefused("proposed releases cannot create direct intents").into());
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
        let actor_id = actor.actor_id();
        let actor_type = actor.actor_type();

        let mut scope = event_store.events.begin_transaction().await?;
        pr_preview::lock_upload(scope.tx(), *artifact_id).await?;
        release_intents::require_replayable(&mut **scope.tx(), *artifact_id).await?;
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
        let is_github = matches!(selection, PipelineSelection::GitHub(_));
        let (stages_json, stage_states) = match selection {
            PipelineSelection::GitHub(environment) => {
                // Serialize duplicate delivery and admission with annotation.
                sqlx::query("SELECT id FROM projects WHERE id=$1 FOR UPDATE")
                    .bind(project_id)
                    .fetch_one(&mut **scope.tx())
                    .await?;
                let bound =
                    github_source::load(scope.tx(), *project_id, *artifact_id, *annotation_id)
                        .await?;
                if bound.deployment.environment != environment
                    || github_source::started(scope.tx(), *annotation_id).await?
                {
                    return Err(
                        ReleaseRefused("wrong GitHub environment or duplicate revision").into(),
                    );
                }
                let stages = PipelineStages::deserialize(&bound.snapshot)?;
                (bound.snapshot, init_stage_states(&stages))
            }
            PipelineSelection::Ordinary(stages) => {
                (serde_json::to_value(&stages)?, init_stage_states(&stages))
            }
        };
        let stage_states_json = serde_json::to_value(&stage_states)?;

        let actor_id = actor.actor_id();
        let actor_type = actor.actor_type();

        pr_preview::lock_upload(scope.tx(), *artifact_id).await?;
        release_intents::require_replayable(&mut **scope.tx(), *artifact_id).await?;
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
        if is_github {
            let same: bool = sqlx::query_scalar(
                "SELECT annotation_id = $2 AND project_id = $3 AND stages = $4
                 FROM release_intents WHERE id = $1",
            )
            .bind(release_intent.id)
            .bind(annotation_id)
            .bind(project_id)
            .bind(&stages_json)
            .fetch_one(&mut **scope.tx())
            .await?;
            if !same {
                return Err(
                    ReleaseRefused("another active intent has a different GitHub binding").into(),
                );
            }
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
mod replay_tests {
    use super::*;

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
             VALUES('preview',$1,$3,'{}','{}',$2,'{}')",
        )
        .bind(original)
        .bind(Uuid::now_v7())
        .bind(serde_json::json!({ (MARKER_KEY): forest_domain::pr_preview::MARKER_VALUE }))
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
        assert!(pr_preview::proposed(&mut tx, intent).await?);
        Ok(())
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn a_finished_native_release_cannot_be_replayed_through_an_artifact_alias(
        db: PgPool,
    ) -> anyhow::Result<()> {
        for receipt in ["native_receipt", "native_intake", "native_proposal"] {
            let artifact = Uuid::now_v7();
            let alias = Uuid::now_v7();
            let upload = Uuid::now_v7();
            sqlx::query("INSERT INTO artifacts (id, artifact_id) VALUES ($1, $3), ($2, $3)")
                .bind(artifact)
                .bind(alias)
                .bind(upload)
                .execute(&db)
                .await?;
            sqlx::query(
                "INSERT INTO release_intents (artifact, annotation_id, project_id, stages, status)
                 VALUES ($1, $2, $3, $4, 'SUCCEEDED')",
            )
            .bind(artifact)
            .bind(Uuid::now_v7())
            .bind(Uuid::now_v7())
            .bind(serde_json::json!({"terraform": {"type": "plan", (receipt): "old-proof"}}))
            .execute(&db)
            .await?;

            for id in [artifact, alias] {
                let error = release_intents::require_replayable(&db, id)
                    .await
                    .unwrap_err();
                assert!(error.is::<ReleaseRefused>(), "{error:#}");
            }
        }

        let fresh = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO release_intents (artifact, annotation_id, project_id, stages, status)
             VALUES ($1, $2, $3, '{\"terraform\":{\"type\":\"plan\",\"forest_github_destination\":\"bound\"}}', 'SUCCEEDED')",
        )
        .bind(fresh)
        .bind(Uuid::now_v7())
        .bind(Uuid::now_v7())
        .execute(&db)
        .await?;
        release_intents::require_replayable(&db, fresh).await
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
