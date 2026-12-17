//! GitHub never retries a failed push delivery, so the protected branch is the
//! durable record: a tip with no push annotation gets one here.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use forage_core::integrations::github_pr::{CommitSha, RepositoryTarget};
use forage_core::integrations::{IntegrationConfig, IntegrationType};
use forage_grpc::Artifact;
use notmad::{Component, ComponentInfo, MadError};
use opentelemetry::metrics::Counter;
use opentelemetry::{KeyValue, global};
use tokio_util::sync::CancellationToken;

use super::intake::{Intent, Observation, valid_login};
use super::route::{PUSH, Route};
use super::wire::{matching_ref, previous_annotation};
use super::{Producer, project_routes};

#[cfg(test)]
mod tests;

const INTERVAL: Duration = Duration::from_secs(60);
const GRACE: Duration = Duration::from_secs(180);

fn reconciled() -> &'static Counter<u64> {
    static COUNTER: OnceLock<Counter<u64>> = OnceLock::new();
    COUNTER.get_or_init(|| {
        global::meter("forage-server")
            .u64_counter("forage.github.push_reconciled")
            .with_description("Protected branch tips released by the reconciler after their push delivery produced no release.")
            .build()
    })
}

#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
struct Source {
    organisation: String,
    repository: u64,
    branch: String,
}

struct Unreleased {
    tip: CommitSha,
    since: Instant,
    fired: bool,
}

pub(crate) struct Reconciler(pub(crate) Arc<Producer>);

impl Component for Reconciler {
    fn info(&self) -> ComponentInfo {
        "forage/github-push-reconciler".into()
    }

    async fn run(&self, cancel: CancellationToken) -> Result<(), MadError> {
        let mut unreleased = HashMap::new();
        let mut tick = tokio::time::interval(INTERVAL);
        loop {
            tokio::select! {
                _ = cancel.cancelled() => break,
                _ = tick.tick() => {}
            }
            if let Err(error) = self.pass(&mut unreleased).await {
                tracing::warn!(%error, "reconciling GitHub push releases failed");
            }
        }
        Ok(())
    }
}

impl Reconciler {
    async fn pass(&self, unreleased: &mut HashMap<Source, Unreleased>) -> anyhow::Result<()> {
        let producer = &self.0;
        let mut seen = Vec::new();
        for integration in producer
            .integrations
            .list_integrations_of_type(IntegrationType::GitHub)
            .await?
        {
            let IntegrationConfig::GitHub {
                installation_id,
                account_id,
                account_login,
                suspended: false,
                ..
            } = &integration.config
            else {
                continue;
            };
            let Ok(owner) = u64::try_from(*account_id) else {
                continue;
            };
            if !integration.enabled {
                continue;
            }
            let organisation = &integration.organisation;
            let destinations = match producer
                .forest
                .github_source_destinations(organisation)
                .await
            {
                Ok(destinations) => destinations,
                Err(error) => {
                    tracing::warn!(%error, %organisation, "reading GitHub source destinations failed");
                    continue;
                }
            };
            let mut sources = BTreeMap::new();
            for destination in &destinations {
                let Some(route) =
                    Route::configured(destination, organisation, |login, configured| {
                        (login.eq_ignore_ascii_case(account_login)
                            && configured.is_none_or(|id| id == *installation_id))
                        .then_some(*installation_id)
                    })
                else {
                    continue;
                };
                sources
                    .entry(Source {
                        organisation: organisation.clone(),
                        repository: route.repository.repository_id(),
                        branch: route.branch().to_owned(),
                    })
                    .or_insert(route.repository.clone());
            }
            for (source, repository) in sources {
                seen.push(source.clone());
                let labels = [
                    KeyValue::new("organisation", source.organisation.clone()),
                    KeyValue::new("repository", repository_name(&repository)),
                    KeyValue::new("branch", source.branch.clone()),
                ];
                reconciled().add(0, &labels);
                let observed = match self
                    .unreleased_tip(&source, &repository, *installation_id, owner, &destinations)
                    .await
                {
                    Ok(Some(observed)) => observed,
                    Ok(None) => {
                        unreleased.remove(&source);
                        continue;
                    }
                    Err(error) => {
                        tracing::warn!(%error, repository = %repository_name(&repository), branch = %source.branch, "checking a GitHub branch tip failed");
                        continue;
                    }
                };
                let Intent::Push { sha } = &observed.intent else {
                    continue;
                };
                let tip = CommitSha::parse(sha)?;
                let now = Instant::now();
                let entry = unreleased.entry(source.clone()).or_insert(Unreleased {
                    tip,
                    since: now,
                    fired: false,
                });
                if !due(entry, tip, now) {
                    continue;
                }
                tracing::warn!(
                    organisation = %source.organisation,
                    repository = %observed.name,
                    branch = %source.branch,
                    sha = %sha,
                    before = observed.before.as_deref().unwrap_or_default(),
                    "GitHub push produced no release; releasing the branch tip"
                );
                if let Err(error) = producer.produce(&observed).await {
                    entry.fired = false;
                    tracing::warn!(%error, repository = %observed.name, "releasing a reconciled GitHub branch tip failed");
                    continue;
                }
                reconciled().add(1, &labels);
            }
        }
        unreleased.retain(|source, _| seen.contains(source));
        Ok(())
    }

    /// `None` unless a route on the branch was released before, one lacks the
    /// tip, and GitHub records the tip as a non-forced update: the webhook
    /// path never releases a forced push either.
    async fn unreleased_tip(
        &self,
        source: &Source,
        repository: &RepositoryTarget,
        installation: i64,
        owner: u64,
        destinations: &[forage_grpc::Destination],
    ) -> anyhow::Result<Option<Observation>> {
        let producer = &self.0;
        let Some(contents) = producer.github.native_contents(repository, owner).await? else {
            return Ok(None);
        };
        let Some(tip) = contents.protected_tip(&source.branch).await? else {
            return Ok(None);
        };
        let mut observed = Observation {
            installation,
            repository: source.repository,
            owner,
            name: repository_name(repository),
            branch: source.branch.clone(),
            intent: Intent::Push {
                sha: tip.as_str().to_owned(),
            },
            actor: None,
            before: None,
            refresh_event: None,
        };
        let mut released = false;
        for (project, routes) in project_routes(destinations, &source.organisation, &observed) {
            let annotations = producer
                .forest
                .project_annotations(&source.organisation, &project)
                .await
                .map_err(anyhow::Error::msg)?;
            released |= release_state(&annotations, &routes[0], tip) == Release::Behind;
        }
        if !released {
            return Ok(None);
        }
        let Some(push) = contents.tip_push(&source.branch, tip).await? else {
            return Ok(None);
        };
        observed.before = Some(push.before.as_str().to_owned());
        observed.actor = push.actor.filter(|login| valid_login(login));
        Ok(Some(observed))
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Release {
    Current,
    Behind,
    Never,
}

fn release_state(annotations: &[Artifact], route: &Route<'_>, tip: CommitSha) -> Release {
    if previous_annotation(annotations, route, tip, None, None).is_some() {
        return Release::Current;
    }
    let pushed = annotations.iter().any(|a| {
        a.source.as_ref().and_then(|s| s.source_type.as_deref()) == Some(PUSH)
            && matching_ref(route, a).is_some()
    });
    if pushed { Release::Behind } else { Release::Never }
}

fn due(unreleased: &mut Unreleased, tip: CommitSha, now: Instant) -> bool {
    if unreleased.tip != tip {
        *unreleased = Unreleased {
            tip,
            since: now,
            fired: false,
        };
    }
    if unreleased.fired || now.duration_since(unreleased.since) < GRACE {
        return false;
    }
    unreleased.fired = true;
    true
}

fn repository_name(repository: &RepositoryTarget) -> String {
    format!("{}/{}", repository.owner(), repository.name())
}
