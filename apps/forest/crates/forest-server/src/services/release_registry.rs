use std::collections::HashMap;

use crate::repositories::error::DbError;
use crate::services::artifact_staging_registry::{
    ArtifactStagingRegistry, ArtifactStagingRegistryState,
};
use crate::services::release_pipeline::PipelineStages;
use anyhow::Context;
use forest_domain::native_route::{Catalog, QueuedTarget, Refused, Route};
use forest_models::{Destination, OrganisationName, ProjectName, ReleaseStatus};
use forest_persistence::native_route;
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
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

#[derive(Debug, Clone)]
pub struct ProjectRecord {
    pub id: Uuid,
    pub organisation: String,
    pub project: String,
    pub readme: String,
    pub description: String,
    pub metadata: ProjectMetadata,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectMetadata {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub git_url: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub homepage: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub docs_url: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub support_url: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub domain: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub owner: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
}

impl ProjectMetadata {
    pub fn is_empty(&self) -> bool {
        self.git_url.is_empty()
            && self.homepage.is_empty()
            && self.docs_url.is_empty()
            && self.support_url.is_empty()
            && self.domain.is_empty()
            && self.owner.is_empty()
            && self.tags.is_empty()
    }
}

fn validate_metadata(m: &ProjectMetadata) -> anyhow::Result<()> {
    const URL_MAX: usize = 512;
    const TEXT_MAX: usize = 256;
    let url_field = |name: &str, value: &str| -> anyhow::Result<()> {
        if value.chars().count() > URL_MAX {
            anyhow::bail!(
                "metadata.{name} exceeds {URL_MAX} chars ({} actual)",
                value.chars().count()
            );
        }
        Ok(())
    };
    let text_field = |name: &str, value: &str| -> anyhow::Result<()> {
        if value.chars().count() > TEXT_MAX {
            anyhow::bail!(
                "metadata.{name} exceeds {TEXT_MAX} chars ({} actual)",
                value.chars().count()
            );
        }
        Ok(())
    };
    url_field("git_url", &m.git_url)?;
    url_field("homepage", &m.homepage)?;
    url_field("docs_url", &m.docs_url)?;
    url_field("support_url", &m.support_url)?;
    text_field("domain", &m.domain)?;
    text_field("owner", &m.owner)?;
    for tag in &m.tags {
        text_field("tags[]", tag)?;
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
        deployment_items: &[crate::services::destination_selector::DeploymentItem],
    ) -> anyhow::Result<ReleaseAnnotation> {
        let metadata = serde_json::to_value(metadata)?;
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
        let annotation_rec = sqlx::query!(
            "
                SELECT id, project_id
                FROM annotations
                WHERE
                    artifact_id = $1
            ",
            artifact_id
        )
        .fetch_one(&self.db)
        .await
        .context("get annotation")?;

        let annotation_id = annotation_rec.id;
        let project_id = annotation_rec.project_id;

        let (organisation, project) = self.get_project_context(&project_id).await?;

        if self.routes.enrolled(project_id, &organisation, &project) {
            let route = self.routes.select(
                project_id,
                &environments,
                &destinations,
                matches!(routing, Routing::Explicit(true)) && !force,
            )?;
            let snapshot = self
                .native_snapshot(route, *artifact_id, annotation_id)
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
                    snapshot,
                    true,
                )
                .await;
        }

        if matches!(routing, Routing::Explicit(true) | Routing::Trigger(true)) {
            let pipeline = pipeline_registry
                .get_enabled_for_project(&project_id)
                .await
                .context("check for pipeline")?
                .context("no enabled release pipeline found for this project")?;

            let stages: PipelineStages =
                serde_json::from_value(pipeline.stages).context("parse pipeline stages")?;
            self.check_unbound_pipeline(&organisation, artifact_id, &stages)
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
                    serde_json::to_value(stages)?,
                    false,
                )
                .await;
        }

        let declared = destination_selector::recorded_declaration(&self.db, artifact_id)
            .await
            .unwrap_or_default()
            .unwrap_or_default();

        let destination_recs = self
            .resolve_destinations(&organisation, &destinations, &environments, &declared)
            .await?;
        self.reject_reserved(&organisation, &destination_recs)?;

        let actor_id = actor.actor_id();
        let actor_type = actor.actor_type();

        let mut scope = event_store.events.begin_transaction().await?;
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
        crate::persistence::repositories::release_intent_display_capture::capture(
            &mut scope,
            &[release_intent.id],
        )
        .await?;
        scope.commit().await?;

        let mut created_releases = Vec::new();

        for dest in &destination_recs {
            use crate::services::release_event_store::CreateReleaseParams;

            event_store
                .create_release(CreateReleaseParams {
                    release_intent_id: release_intent.id,
                    project_id,
                    destination_id: dest.id,
                    artifact_id: *artifact_id,
                    actor: actor.clone(),
                    force,
                    stage_id: None,
                })
                .await
                .context(anyhow::anyhow!(
                    "create release: {} to {}",
                    artifact_id,
                    dest.id
                ))?;

            created_releases.push(CreatedRelease {
                destination: dest.name.clone(),
                environment: dest.environment.clone(),
            });
        }

        Ok(CreatedReleaseIntent {
            release_intent_id: release_intent.id,
            releases: created_releases,
            organisation,
            project,
            activated_stages: Vec::new(),
        })
    }

    fn reject_reserved(
        &self,
        organisation: &str,
        targets: &[DestinationRec],
    ) -> anyhow::Result<()> {
        if targets
            .iter()
            .any(|d| self.routes.reserved(organisation, d.id, &d.name))
        {
            return Err(Refused("destination reserved for a native pipeline").into());
        }
        Ok(())
    }

    async fn check_unbound_pipeline(
        &self,
        org: &str,
        artifact: &Uuid,
        stages: &PipelineStages,
    ) -> anyhow::Result<()> {
        use crate::services::release_pipeline::StageConfig;
        if !self.routes.protects_org(org) {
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
        let mut candidates = self.destination_candidates(org, &[], &envs).await?;
        candidates.retain(|d| self.routes.reserved(org, d.id, &d.name));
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

    async fn native_snapshot(
        &self,
        route: &Route,
        artifact: Uuid,
        annotation: Uuid,
    ) -> anyhow::Result<serde_json::Value> {
        let authority = native_route::authority(&self.db, route, artifact, annotation).await?
            .ok_or(Refused("missing or ambiguous native project, annotation, environment, destination or pipeline"))?;
        route.verify_source(
            artifact,
            &authority.reference,
            authority.items.as_ref().ok_or(Refused("no deployment"))?,
        )?;
        let stages: PipelineStages =
            serde_json::from_value(authority.stages).map_err(|_| Refused("invalid pipeline"))?;
        let snapshot = route.snapshot(&serde_json::to_value(stages)?)?;
        self.artifacts.verified_deployment(artifact, route).await?;
        Ok(snapshot)
    }

    pub(crate) async fn dispatch_branch(
        &self,
        release: &crate::services::release_event_store::ReleaseState,
        dest: Option<&Destination>,
    ) -> anyhow::Result<Option<String>> {
        let job = native_route::dispatch(&self.db, release.release_id).await?;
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
            return Ok(job.branch);
        };
        route.check_dispatch(
            &release.mode,
            job.stage.as_deref(),
            job.states
                .as_ref()
                .ok_or(Refused("missing native receipt"))?,
            release.release_id,
        )?;
        let current = self
            .native_snapshot(route, release.artifact_id, job.annotation_id)
            .await?;
        if job.stages.as_ref() != Some(&current) {
            return Err(Refused("native binding changed since admission").into());
        }
        Ok(job.branch)
    }

    async fn destination_candidates(
        &self,
        organisation: &str,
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
              AND CASE WHEN $4::bool
                       THEN d.name = ANY($1)
                       ELSE e.name = ANY($2)
                  END
            "#,
            destinations,
            environments,
            organisation,
            by_name,
        )
        .fetch_all(&self.db)
        .await
        .context("resolve destinations")
    }

    async fn resolve_destinations(
        &self,
        organisation: &str,
        destinations: &[String],
        environments: &[String],
        declared: &[crate::services::destination_selector::DeploymentItem],
    ) -> anyhow::Result<Vec<DestinationRec>> {
        let by_name = !destinations.is_empty();
        let recs = self
            .destination_candidates(organisation, destinations, environments)
            .await?;
        if by_name {
            let found: std::collections::BTreeSet<&str> =
                recs.iter().map(|r| r.name.as_str()).collect();
            let missing: Vec<&str> = destinations
                .iter()
                .map(String::as_str)
                .filter(|name| !found.contains(name))
                .collect();

            if !missing.is_empty() {
                anyhow::bail!(
                    "no destination named {} in organisation {organisation}",
                    missing.join(", "),
                );
            }
        }

        if recs.is_empty() {
            anyhow::bail!(
                "found no destinations in organisation {organisation} for requested environment"
            );
        }

        if by_name {
            for rec in &recs {
                let declared_here: Vec<&str> =
                    destination_selector::selectors_for_env(declared, &rec.environment);
                if !declared_here.is_empty()
                    && !declared.iter().any(|item| {
                        destination_selector::selects(item, &rec.name, &rec.destination_type)
                    })
                {
                    tracing::warn!(
                        destination = %rec.name,
                        environment = %rec.environment,
                        "released to a destination this project does not declare, because it was named explicitly"
                    );
                }
            }

            return Ok(recs);
        }

        let mut by_environment: std::collections::BTreeMap<String, Vec<DestinationRec>> =
            std::collections::BTreeMap::new();
        for rec in recs {
            by_environment
                .entry(rec.environment.clone())
                .or_default()
                .push(rec);
        }

        let mut selected = Vec::new();
        for (environment, candidates) in by_environment {
            match destination_selector::narrow_to_declared(
                candidates,
                declared,
                &environment,
                |rec| (rec.name.as_str(), rec.destination_type.as_str()),
            ) {
                Ok(mut narrowed) => selected.append(&mut narrowed),
                Err(message) => anyhow::bail!(message),
            }
        }

        Ok(selected)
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
        let annotation_rec = sqlx::query!(
            "
                SELECT id, project_id
                FROM annotations
                WHERE
                    artifact_id = $1
            ",
            artifact_id
        )
        .fetch_one(&self.db)
        .await
        .context("get annotation")?;

        let annotation_id = annotation_rec.id;
        let project_id = annotation_rec.project_id;

        let (organisation, project) = self.get_project_context(&project_id).await?;
        if self.routes.enrolled(project_id, &organisation, &project) {
            return Err(Refused("direct failure reports cannot create native intents").into());
        }

        let declared = destination_selector::recorded_declaration(&self.db, artifact_id)
            .await
            .unwrap_or_default()
            .unwrap_or_default();

        let destination_recs = self
            .resolve_destinations(&organisation, &destinations, &environments, &declared)
            .await?;
        self.reject_reserved(&organisation, &destination_recs)?;

        let actor_id = actor.actor_id();
        let actor_type = actor.actor_type();

        let mut scope = event_store.events.begin_transaction().await?;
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

            event_store
                .create_failed_release(
                    CreateReleaseParams {
                        release_intent_id: release_intent.id,
                        project_id,
                        destination_id: dest.id,
                        artifact_id: *artifact_id,
                        actor: actor.clone(),
                        force: false,
                        stage_id: None,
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
                destination: dest.name.clone(),
                environment: dest.environment.clone(),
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
        stages_json: serde_json::Value,
        guarded: bool,
    ) -> anyhow::Result<CreatedReleaseIntent> {
        use crate::services::release_pipeline::init_stage_states;

        let stages = PipelineStages::deserialize(&stages_json).context("parse pipeline stages")?;
        let stage_states = init_stage_states(&stages);
        let stage_states_json = serde_json::to_value(&stage_states)?;

        let actor_id = actor.actor_id();
        let actor_type = actor.actor_type();

        let mut scope = event_store.events.begin_transaction().await?;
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

    pub async fn update_project_readme(
        &self,
        organisation: &str,
        project: &str,
        readme: &str,
    ) -> anyhow::Result<ProjectRecord> {
        const MAX_README_BYTES: usize = 64 * 1024;
        if readme.len() > MAX_README_BYTES {
            anyhow::bail!(
                "readme exceeds {MAX_README_BYTES} bytes ({} actual)",
                readme.len()
            );
        }

        let rec = sqlx::query!(
            r#"UPDATE projects
               SET readme = $3, updated = now()
               WHERE organisation = $1 AND project = $2
               RETURNING id, organisation, project, readme, description,
                         metadata as "metadata: sqlx::types::Json<ProjectMetadata>""#,
            organisation,
            project,
            readme,
        )
        .fetch_optional(&self.db)
        .await
        .context("update project readme")?;

        let rec = rec.context("project not found")?;
        Ok(ProjectRecord {
            id: rec.id,
            organisation: rec.organisation,
            project: rec.project,
            readme: rec.readme,
            description: rec.description,
            metadata: rec.metadata.0,
        })
    }

    pub async fn update_project_description(
        &self,
        organisation: &str,
        project: &str,
        description: &str,
    ) -> anyhow::Result<ProjectRecord> {
        const MAX_DESCRIPTION_CHARS: usize = 4096;
        if description.chars().count() > MAX_DESCRIPTION_CHARS {
            anyhow::bail!(
                "description exceeds {MAX_DESCRIPTION_CHARS} chars ({} actual)",
                description.chars().count()
            );
        }

        let rec = sqlx::query!(
            r#"UPDATE projects
               SET description = $3, updated = now()
               WHERE organisation = $1 AND project = $2
               RETURNING id, organisation, project, readme, description,
                         metadata as "metadata: sqlx::types::Json<ProjectMetadata>""#,
            organisation,
            project,
            description,
        )
        .fetch_optional(&self.db)
        .await
        .context("update project description")?;

        let rec = rec.context("project not found")?;
        Ok(ProjectRecord {
            id: rec.id,
            organisation: rec.organisation,
            project: rec.project,
            readme: rec.readme,
            description: rec.description,
            metadata: rec.metadata.0,
        })
    }

    pub async fn update_project_metadata(
        &self,
        organisation: &str,
        project: &str,
        metadata: ProjectMetadata,
    ) -> anyhow::Result<ProjectRecord> {
        validate_metadata(&metadata)?;

        let rec = sqlx::query!(
            r#"UPDATE projects
               SET metadata = $3, updated = now()
               WHERE organisation = $1 AND project = $2
               RETURNING id, organisation, project, readme, description,
                         metadata as "metadata: sqlx::types::Json<ProjectMetadata>""#,
            organisation,
            project,
            sqlx::types::Json(&metadata) as _,
        )
        .fetch_optional(&self.db)
        .await
        .context("update project metadata")?;

        let rec = rec.context("project not found")?;
        Ok(ProjectRecord {
            id: rec.id,
            organisation: rec.organisation,
            project: rec.project,
            readme: rec.readme,
            description: rec.description,
            metadata: rec.metadata.0,
        })
    }

    pub async fn update_project_fields(
        &self,
        organisation: &str,
        project: &str,
        readme: Option<&str>,
        description: Option<&str>,
        metadata: Option<ProjectMetadata>,
        visibility: Option<ProjectVisibility>,
    ) -> anyhow::Result<ProjectRecord> {
        const MAX_README_BYTES: usize = 64 * 1024;
        const MAX_DESCRIPTION_CHARS: usize = 4096;

        if let Some(r) = readme {
            if r.len() > MAX_README_BYTES {
                anyhow::bail!(
                    "readme exceeds {MAX_README_BYTES} bytes ({} actual)",
                    r.len()
                );
            }
        }
        if let Some(d) = description {
            if d.chars().count() > MAX_DESCRIPTION_CHARS {
                anyhow::bail!(
                    "description exceeds {MAX_DESCRIPTION_CHARS} chars ({} actual)",
                    d.chars().count()
                );
            }
        }
        if let Some(m) = &metadata {
            validate_metadata(m)?;
        }

        let metadata_json = metadata.map(sqlx::types::Json);

        let rec = sqlx::query!(
            r#"UPDATE projects
               SET readme = COALESCE($3, readme),
                   description = COALESCE($4, description),
                   metadata = COALESCE($5, metadata),
                   visibility = COALESCE($6, visibility),
                   updated = now()
               WHERE organisation = $1 AND project = $2
               RETURNING id, organisation, project, readme, description,
                         metadata as "metadata: sqlx::types::Json<ProjectMetadata>""#,
            organisation,
            project,
            readme,
            description,
            metadata_json as _,
            visibility.map(ProjectVisibility::as_str),
        )
        .fetch_optional(&self.db)
        .await
        .context("update project fields")?;

        let rec = rec.context("project not found")?;
        Ok(ProjectRecord {
            id: rec.id,
            organisation: rec.organisation,
            project: rec.project,
            readme: rec.readme,
            description: rec.description,
            metadata: rec.metadata.0,
        })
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
    pub stage_type: crate::services::release_pipeline::StageType,
}

pub struct CreatedRelease {
    pub destination: String,
    pub environment: String,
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
        validate_metadata(&ProjectMetadata::default()).unwrap();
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
        validate_metadata(&m).unwrap();
    }

    #[test]
    fn validate_metadata_does_not_check_url_wellformedness() {
        let m = ProjectMetadata {
            git_url: "not a url".into(),
            ..Default::default()
        };
        validate_metadata(&m).unwrap();
    }

    #[test]
    fn validate_metadata_rejects_oversized_url() {
        let m = ProjectMetadata {
            git_url: "x".repeat(513),
            ..Default::default()
        };
        let err = validate_metadata(&m).unwrap_err().to_string();
        assert!(err.contains("git_url"), "{err}");
        assert!(err.contains("exceeds"), "{err}");
    }

    #[test]
    fn validate_metadata_rejects_oversized_text_field() {
        let m = ProjectMetadata {
            owner: "x".repeat(257),
            ..Default::default()
        };
        let err = validate_metadata(&m).unwrap_err().to_string();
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProjectVisibility {
    Public,
    Private,
}

impl ProjectVisibility {
    pub fn parse(value: &str) -> Result<Self, tonic::Status> {
        match value {
            "public" => Ok(Self::Public),
            "private" => Ok(Self::Private),
            other => Err(tonic::Status::invalid_argument(format!(
                "visibility must be \"public\" or \"private\", got {other:?}"
            ))),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Public => "public",
            Self::Private => "private",
        }
    }
}
