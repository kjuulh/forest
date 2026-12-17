//! Packages opted-in GitHub sources for ordinary Forest release annotation.

mod intake;
mod reconcile;
mod release;
pub(crate) mod rollout;
mod route;
#[cfg(test)]
mod tests;
mod wire;

use std::collections::BTreeMap;
use std::sync::Arc;

use forage_core::integrations::github_pr::{CommitSha, PrTarget};
use forage_core::integrations::{IntegrationConfig, IntegrationError, IntegrationStore};
use forage_grpc::Destination;
use notmad::{Component, ComponentInfo, MadError};
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use crate::forest_client::GrpcForestClient;
use crate::providers::GitHubApp;
use crate::providers::github_annotations::GitHubAnnotationError;
use crate::providers::github_annotations::pr_inputs::native::PrRevision;
use intake::{Intent, Observation};
pub(crate) use reconcile::Reconciler;
use route::Route;

pub(crate) enum IngestError {
    Invalid,
    Unavailable,
}

type ProjectRoutes<'a> = BTreeMap<String, Vec<Route<'a>>>;

fn project_routes<'a>(
    destinations: &'a [Destination],
    organisation: &str,
    observed: &Observation,
) -> ProjectRoutes<'a> {
    let mut projects = BTreeMap::<_, Vec<_>>::new();
    for route in destinations
        .iter()
        .filter_map(|d| Route::from_destination(d, organisation, observed))
    {
        let routes = projects.entry(route.project_name().to_owned()).or_default();
        routes.push(route);
    }
    projects
}

pub(crate) struct Producer {
    pub(crate) github: Arc<GitHubApp>,
    pub(crate) integrations: Arc<dyn IntegrationStore>,
    pub(crate) forest: Arc<GrpcForestClient>,
    pub(crate) tasks: TaskTracker,
}

pub(crate) struct Drain(pub(crate) Arc<Producer>);

impl Component for Drain {
    fn info(&self) -> ComponentInfo {
        "forage/github-source-drain".into()
    }

    async fn run(&self, cancel: CancellationToken) -> Result<(), MadError> {
        cancel.cancelled().await;
        self.0.tasks.close();
        if !self.0.tasks.is_empty() {
            tracing::info!(
                in_flight = self.0.tasks.len(),
                "waiting for GitHub sources before shutdown"
            );
        }
        self.0.tasks.wait().await;
        Ok(())
    }
}

impl Producer {
    pub(crate) async fn ingest(
        self: &Arc<Self>,
        event: &str,
        body: &[u8],
    ) -> Result<(), IngestError> {
        let Some(observed) = intake::verified(event, body).map_err(|()| IngestError::Invalid)?
        else {
            return Ok(());
        };
        // GitHub closes webhook requests after ten seconds. Keep packaging a
        // large root even if the request ends before the annotation is ready.
        if self.tasks.is_closed() {
            return Err(IngestError::Unavailable);
        }
        let producer = self.clone();
        let task = self.tasks.spawn(async move {
            match producer.produce(&observed).await {
                Ok(()) => Ok(()),
                Err(error) if error.downcast_ref().is_some_and(permanent_github_refusal) => {
                    tracing::warn!(%error, "signed GitHub source refused");
                    Ok(())
                }
                Err(error) => {
                    tracing::warn!(%error, repository = %observed.name, "GitHub source failed; redeliver the webhook");
                    Err(IngestError::Unavailable)
                }
            }
        });
        // Never acknowledge an unfinished delivery. On a disconnected
        // request the task keeps running; redelivery reuses the annotation.
        task.await.map_err(|_| IngestError::Unavailable)?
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

    async fn produce(&self, observed: &Observation) -> anyhow::Result<()> {
        let Some((organisation, integration)) = self.live_binding(observed).await? else {
            return Ok(());
        };
        let destinations = self
            .forest
            .github_source_destinations(&organisation)
            .await?;
        let projects = project_routes(&destinations, &organisation, observed);
        let Some(route) = projects.values().next().and_then(|routes| routes.first()) else {
            return Ok(());
        };
        let repository = route.repository.clone();
        let branch = &observed.branch;
        let Some(contents) = self
            .github
            .native_contents(&repository, observed.owner)
            .await?
        else {
            return Ok(());
        };
        let Some(tip) = contents.protected_tip(branch).await? else {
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
                let target = PrTarget::new(repository.clone(), number.get(), head.clone(), 1)?;
                match self.github.native_pr_revision(&target, branch, tip).await? {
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
        let pull_number = preview.as_ref().map(|(target, _)| target.number());
        let mut checked = Vec::new();
        for (project, routes) in projects {
            let annotations = self
                .forest
                .project_annotations(&organisation, &project)
                .await
                .map_err(anyhow::Error::msg)?;
            if let Some(previous) = wire::previous_annotation(
                &annotations,
                &routes[0],
                sha,
                pull_number,
                observed.refresh_event.as_deref(),
            ) {
                // A previous attempt can have committed the annotation but
                // not yet started its trigger. Let Forest resume the same upload.
                self.forest
                    .annotate_github_source(wire::annotation(
                        &routes[0],
                        previous.artifact_id.clone(),
                        sha,
                        pull_number,
                        &wire::Details {
                            refresh_event: observed.refresh_event.clone(),
                            ..Default::default()
                        },
                    ))
                    .await?;
            } else {
                checked.push(routes);
            }
        }
        if checked.is_empty() {
            return Ok(());
        }
        let details = wire::Details {
            commit: contents
                .commit_details(preview.as_ref().map_or(sha, |(_, revision)| revision.head))
                .await?,
            pull_request: match pull_request {
                Some(pull_request) => Some(pull_request),
                None => {
                    self.github
                        .native_merged_pull_request(&repository, branch, sha)
                        .await?
                }
            },
            actor: observed.actor.clone(),
            before: observed.before.clone(),
            refresh_event: observed.refresh_event.clone(),
        };
        let mut packages = BTreeMap::<_, Option<Vec<_>>>::new();
        for routes in &checked {
            let mut files = Vec::new();
            for route in routes {
                let package = match packages.entry(route.exclude()) {
                    std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
                    std::collections::btree_map::Entry::Vacant(entry) => {
                        let packaged = contents
                            .package(
                                sha,
                                preview.as_ref().map(|(_, revision)| *revision),
                                route.exclude(),
                            )
                            .await;
                        let encoded = match packaged {
                            Ok(Some(source)) => wire::encode_source(source),
                            Ok(None) => anyhow::bail!("GitHub test merge parents are stale"),
                            Err(error) => Err(error),
                        };
                        entry.insert(match encoded {
                            Ok(encoded) => Some(encoded),
                            Err(error) if permanent_github_refusal(&error) => {
                                tracing::warn!(%error, "GitHub source package refused");
                                None
                            }
                            Err(error) => return Err(error.into()),
                        })
                    }
                };
                if let Some(package) = package {
                    files.extend(wire::package_for(route, package.iter().cloned()));
                }
            }
            if files.is_empty() {
                continue;
            }
            let artifact_id = self
                .forest
                .upload_deployment_files(files)
                .await
                .map_err(anyhow::Error::msg)?;
            let Some(tip) = contents.protected_tip(branch).await? else {
                return Ok(());
            };
            if let Some((target, revision)) = &preview {
                match self.github.native_pr_revision(target, branch, tip).await? {
                    PrRevision::Current(now, _) if now == *revision => {}
                    PrRevision::Ineligible => return Ok(()),
                    PrRevision::Current(..) | PrRevision::Pending => {
                        anyhow::bail!("GitHub test merge changed after upload")
                    }
                }
            } else if current_push_revision(sha, tip).is_none() {
                return Ok(());
            }
            if !self
                .live_binding(observed)
                .await?
                .is_some_and(|(org, id)| org == organisation && id == integration)
            {
                return Ok(());
            }
            self.forest
                .annotate_github_source(wire::annotation(
                    &routes[0],
                    artifact_id,
                    sha,
                    pull_number,
                    &details,
                ))
                .await?;
        }
        Ok(())
    }
}

fn current_push_revision(signed: CommitSha, tip: CommitSha) -> Option<CommitSha> {
    (signed == tip).then_some(signed)
}

fn permanent_github_refusal(error: &GitHubAnnotationError) -> bool {
    match error {
        GitHubAnnotationError::InvalidResponse | GitHubAnnotationError::PermissionDenied => true,
        GitHubAnnotationError::Rejected(status) => status.is_client_error(),
        _ => false,
    }
}
