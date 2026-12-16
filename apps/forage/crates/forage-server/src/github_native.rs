//! Produces signed GitHub sources for opted-in Terraform destinations.

mod intake;
mod release;
pub(crate) mod rollout;
mod route;
#[cfg(test)]
mod tests;
mod wire;

use std::sync::Arc;
use std::time::Duration;

use forage_core::integrations::github_pr::{CommitSha, PrTarget};
use forage_core::integrations::{IntegrationConfig, IntegrationError, IntegrationStore};
use mire::{
    CommandError, EventHandler, EventStore, EventStoreError, HandledEvent, ProjectionRunner,
};
use notmad::{Component, ComponentInfo, MadError};
use tokio_util::sync::CancellationToken;

use crate::forest_client::GrpcForestClient;
use crate::providers::GitHubApp;
use crate::providers::github_annotations::GitHubAnnotationError;
use crate::providers::github_annotations::pr_inputs::native::PrRevision;
use intake::{Event, Intent, Observation, Receipt};
use route::Route;

pub(crate) enum IngestError {
    Invalid,
    Unavailable,
}

const SUBSCRIPTION: &str = "forage-github-native-intake-v1";
const DELIVERY_WINDOW: chrono::Duration = chrono::Duration::minutes(10);

pub(crate) struct Producer {
    pub(crate) github: Arc<GitHubApp>,
    pub(crate) integrations: Arc<dyn IntegrationStore>,
    pub(crate) forest: Arc<GrpcForestClient>,
    pub(crate) events: EventStore,
}

impl Producer {
    pub(crate) async fn ingest(
        &self,
        event: &str,
        delivery: &str,
        body: &[u8],
    ) -> Result<(), IngestError> {
        let Some((id, observation)) =
            intake::verified(event, delivery, body).map_err(|()| IngestError::Invalid)?
        else {
            return Ok(());
        };
        let Some((organisation, integration)) = self
            .live_binding(&observation)
            .await
            .map_err(|_| IngestError::Unavailable)?
        else {
            return Ok(());
        };
        let destinations = self
            .forest
            .github_source_destinations(&organisation)
            .await
            .map_err(|_| IngestError::Unavailable)?;
        let routes = destinations
            .iter()
            .filter_map(|d| Route::from_destination(d, &organisation, &observation))
            .map(|r| r.fingerprint)
            .collect();
        // Record even a no-match receipt: adding opt-in later cannot retarget this delivery.
        record(
            &self.events,
            &id,
            Event::Received {
                observation,
                organisation,
                integration,
                routes,
            },
        )
        .await
        .map_err(|_| IngestError::Unavailable)
    }

    async fn live_binding(
        &self,
        observed: &Observation,
    ) -> Result<Option<(String, String)>, IntegrationError> {
        let Some((org, id)) = self
            .integrations
            .get_github_installation_binding(observed.installation)
            .await?
        else {
            return Ok(None);
        };
        let integration = match self.integrations.get_integration(&org, &id).await {
            Ok(config) => config,
            Err(IntegrationError::NotFound(_)) => return Ok(None),
            Err(error) => return Err(error),
        };
        let owner = observed.name.split_once('/').map(|(owner, _)| owner);
        Ok((integration.enabled && matches!(integration.config,
            IntegrationConfig::GitHub { installation_id, suspended: false, account_login, .. }
                if installation_id == observed.installation && owner.is_some_and(|owner| owner.eq_ignore_ascii_case(&account_login))))
            .then_some((org, id)))
    }

    async fn binding_matches(
        &self,
        observed: &Observation,
        org: &str,
        id: &str,
    ) -> anyhow::Result<bool> {
        Ok(self
            .live_binding(observed)
            .await
            .map_err(|_| anyhow::anyhow!("read GitHub source binding"))?
            .is_some_and(|(current_org, current_id)| current_org == org && current_id == id))
    }

    async fn produce(
        &self,
        route: Route<'_>,
        observed: &Observation,
        integration: &str,
    ) -> anyhow::Result<()> {
        if !self
            .binding_matches(observed, route.organisation, integration)
            .await?
        {
            return Ok(());
        }
        let Some(contents) = self
            .github
            .native_contents(&route.repository, observed.owner)
            .await?
        else {
            return Ok(());
        };
        let Some(tip) = contents.protected_tip(route.branch()).await? else {
            return Ok(());
        };
        let (sha, preview, pull_request) = match &observed.intent {
            Intent::Push { sha } => {
                let Some(sha) = current_push_revision(CommitSha::parse(sha)?, tip) else {
                    return Ok(());
                };
                (sha, None, None)
            }
            Intent::Preview { number, head } => {
                let target =
                    PrTarget::new(route.repository.clone(), number.get(), head.clone(), 1)?;
                match self
                    .github
                    .native_pr_revision(&target, route.branch(), tip)
                    .await?
                {
                    PrRevision::Current(revision, pull_request) => (
                        revision.candidate,
                        Some((target, revision)),
                        Some(*pull_request),
                    ),
                    PrRevision::Pending => anyhow::bail!("GitHub test merge is pending"),
                    PrRevision::Ineligible => return Ok(()),
                }
            }
        };
        let Some(package) = contents
            .package(
                sha,
                preview.as_ref().map(|(_, revision)| *revision),
                route.exclude(),
            )
            .await?
        else {
            anyhow::bail!("GitHub test merge parents are stale");
        };
        let described = preview.as_ref().map_or(sha, |(_, revision)| revision.head);
        let details = wire::Details {
            commit: contents.commit_details(described).await?,
            pull_request: match pull_request {
                Some(pull_request) => Some(pull_request),
                None => {
                    self.github
                        .native_merged_pull_request(&route.repository, route.branch(), sha)
                        .await?
                }
            },
            actor: observed.actor.as_ref().map(|actor| actor.login.clone()),
            before: observed.before.clone(),
        };
        let (files, pins) = wire::encode_package(&route, package.files)?;
        let artifact_id = self
            .forest
            .upload_deployment_files(files)
            .await
            .map_err(anyhow::Error::msg)?;
        // Upload is not authority: verify the exact repository and revision again before submitting.
        if !contents
            .repository_matches(&route.repository, observed.owner)
            .await?
        {
            return Ok(());
        }
        let Some(tip) = contents.protected_tip(route.branch()).await? else {
            return Ok(());
        };
        if let Some((target, revision)) = &preview {
            match self
                .github
                .native_pr_revision(target, route.branch(), tip)
                .await?
            {
                PrRevision::Current(now, _) if now == *revision => {}
                PrRevision::Ineligible => return Ok(()),
                PrRevision::Current(..) | PrRevision::Pending => {
                    anyhow::bail!("GitHub test merge changed after upload")
                }
            }
        } else if current_push_revision(sha, tip).is_none() {
            return Ok(());
        }
        let live = self
            .forest
            .github_source_destinations(route.organisation)
            .await?;
        if !live
            .iter()
            .filter_map(|d| Route::from_destination(d, route.organisation, observed))
            .any(|r| r.fingerprint == route.fingerprint)
            || !self
                .binding_matches(observed, route.organisation, integration)
                .await?
        {
            return Ok(());
        }
        let mut annotation =
            wire::annotation(&route, artifact_id, pins, sha, preview.as_ref(), &details);
        if preview.is_some() {
            annotation.metadata.insert(
                "forest_github_protected_lock".into(),
                package.protected_lock.to_string(),
            );
        }
        self.forest.annotate_github_source(annotation).await
    }
}

fn current_push_revision(signed: CommitSha, tip: CommitSha) -> Option<CommitSha> {
    (signed == tip).then_some(signed)
}

async fn record(events: &EventStore, id: &str, event: Event) -> anyhow::Result<()> {
    match events.repository::<Receipt>().send(id, event).await {
        // This stream has exactly one possible write. A racing append is a receipt, not a lost write.
        Ok(_)
        | Err(CommandError::Store(EventStoreError::ConcurrencyConflict {
            expected: 0,
            actual: 1,
            ..
        })) => Ok(()),
        Err(error) => Err(error.into()),
    }
}

struct IntakeHandler(Arc<Producer>);

impl EventHandler for IntakeHandler {
    type Aggregate = Receipt;

    async fn handle(&self, event: HandledEvent<Event>) -> anyhow::Result<()> {
        if chrono::Utc::now() - event.created_at() >= DELIVERY_WINDOW {
            tracing::warn!("signed GitHub source delivery expired");
            return Ok(());
        }
        let Event::Received {
            observation,
            organisation,
            integration,
            routes,
        } = event.event;
        if routes.is_empty()
            || !self
                .0
                .binding_matches(&observation, &organisation, &integration)
                .await?
        {
            return Ok(());
        }
        let destinations = self
            .0
            .forest
            .github_source_destinations(&organisation)
            .await?;
        for route in destinations
            .iter()
            .filter_map(|d| Route::from_destination(d, &organisation, &observation))
        {
            if !routes.contains(&route.fingerprint) {
                continue;
            }
            match self.0.produce(route, &observation, &integration).await {
                Err(error) if permanent_github_refusal(&error) => {
                    tracing::warn!("signed GitHub source refused")
                }
                result => result?,
            }
        }
        Ok(())
    }
}

fn permanent_github_refusal(error: &anyhow::Error) -> bool {
    match error.downcast_ref::<GitHubAnnotationError>() {
        Some(GitHubAnnotationError::InvalidResponse | GitHubAnnotationError::PermissionDenied) => {
            true
        }
        Some(GitHubAnnotationError::Rejected(status)) => status.is_client_error(),
        _ => false,
    }
}

pub(crate) struct Worker(pub Arc<Producer>);

impl Component for Worker {
    fn info(&self) -> ComponentInfo {
        "forage/github-native-source".into()
    }

    async fn run(&self, cancel: CancellationToken) -> Result<(), MadError> {
        while !cancel.is_cancelled() {
            let runner = ProjectionRunner::builder(self.0.events.clone())
                .idle_backstop_interval(Duration::from_secs(2))
                .max_attempts(1)
                .subscribe(SUBSCRIPTION, IntakeHandler(self.0.clone()))
                .build();
            let mut delay = 15 + rand::random_range(0..10);
            if let Err(error) = runner.run(cancel.clone()).await {
                tracing::warn!("signed GitHub source delivery deferred");
                if let Some(GitHubAnnotationError::RateLimited(limit)) = error.downcast_ref() {
                    let now = chrono::Utc::now().timestamp().max(0) as u64;
                    delay = limit
                        .reset_unix_seconds
                        .unwrap_or_default()
                        .saturating_sub(now)
                        .max(limit.retry_after_seconds.unwrap_or_default())
                        .clamp(60, 86400);
                }
            }
            tokio::select! {
                _ = cancel.cancelled() => break,
                _ = tokio::time::sleep(Duration::from_secs(delay)) => {}
            }
        }
        Ok(())
    }
}
