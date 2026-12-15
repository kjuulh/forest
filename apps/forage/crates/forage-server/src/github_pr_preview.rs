//! One explicitly enrolled PR can receive validation-only previews. Reuse the
//! signed GitHub intake, Forest's org event subscriber, and the App adapter.

use std::num::NonZeroU64;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use forage_core::integrations::github_pr::observation::{Hint, decode_verified};
use forage_core::integrations::github_pr::{AnnotationView, RepositoryTarget, render};
use forage_core::integrations::{IntegrationConfig, IntegrationStore};
use forage_grpc::record_github_pr_observation_request;
use notmad::{Component, ComponentInfo, MadError};
use serde::Deserialize;
use tokio_util::sync::CancellationToken;

use crate::durable_subscription::{DurableSubscription, run_reconnecting};
use crate::forest_client::{GrpcForestClient, service_request};
use crate::providers::GitHubApp;
use crate::providers::github_annotations::GitHubAnnotationError;
use crate::providers::github_annotations::validation::{ValidationRead, ValidationSpec};

const GITHUB_ACTIONS: NonZeroU64 = NonZeroU64::new(15368).unwrap();
const SUBSCRIPTION: DurableSubscription = DurableSubscription {
    name: "forage-github-pr-preview-v1",
    resource_type: "github_pr_observation",
    from_latest: false,
};

#[derive(Clone)]
pub(crate) struct Scope {
    organisation: String,
    repository: RepositoryTarget,
    pull_request: NonZeroU64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ScopeConfig {
    organisation: String,
    installation_id: NonZeroU64,
    repository_id: NonZeroU64,
    owner: String,
    repository: String,
    pull_request: NonZeroU64,
}

pub(crate) fn parse_scope(value: &str) -> Result<Scope, String> {
    let input: ScopeConfig = serde_json::from_str(value)
        .map_err(|_| "expected an organisation, installation_id, repository_id, owner, repository and pull_request JSON object".to_owned())?;
    if !(1..=100).contains(&input.organisation.len())
        || !input
            .organisation
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
        || i64::try_from(input.installation_id.get()).is_err()
        || i64::try_from(input.repository_id.get()).is_err()
        || i64::try_from(input.pull_request.get()).is_err()
    {
        return Err("invalid organisation or GitHub identity".into());
    }
    let repository = RepositoryTarget::new(
        input.installation_id.get(),
        input.repository_id.get(),
        input.owner,
        input.repository,
    )
    .map_err(|error| error.to_string())?;
    Ok(Scope {
        organisation: input.organisation,
        repository,
        pull_request: input.pull_request,
    })
}

impl Scope {
    fn wants_event(&self, event: &forage_grpc::OrgEvent) -> bool {
        event.organisation == self.organisation
            && event.resource_type == SUBSCRIPTION.resource_type
            && event
                .metadata
                .get("installation_id")
                .and_then(|id| id.parse().ok())
                == Some(self.repository.installation_id())
            && event
                .metadata
                .get("repository_id")
                .and_then(|id| id.parse().ok())
                == Some(self.repository.repository_id())
            && match event.action.as_str() {
                "pull_request" => {
                    event.resource_id.parse::<NonZeroU64>().ok() == Some(self.pull_request)
                }
                "branch_moved" | "validation_finished" | "check_rerequested" => true,
                _ => false,
            }
    }
}

pub(crate) struct Bot {
    scope: Scope,
    github: Arc<GitHubApp>,
    integrations: Arc<dyn IntegrationStore>,
    forest: Arc<GrpcForestClient>,
    db: sqlx::PgPool,
    app_id: NonZeroU64,
    provider_not_before: Mutex<Option<Instant>>,
}

impl Bot {
    pub(crate) fn new(
        scope: Scope,
        github: Arc<GitHubApp>,
        integrations: Arc<dyn IntegrationStore>,
        forest: Arc<GrpcForestClient>,
        db: sqlx::PgPool,
    ) -> anyhow::Result<Self> {
        anyhow::ensure!(
            forest.service_account_key().is_some(),
            "FORAGE_GITHUB_PR_PREVIEW requires FOREST_SERVICE_ACCOUNT_API_KEY"
        );
        let app_id = github.annotation_app_id()?;
        anyhow::ensure!(
            !github.webhook_secret.is_empty(),
            "FORAGE_GITHUB_PR_PREVIEW requires GITHUB_APP_WEBHOOK_SECRET"
        );
        Ok(Self {
            scope,
            github,
            integrations,
            forest,
            db,
            app_id,
            provider_not_before: Mutex::new(None),
        })
    }

    pub(crate) async fn ingest(
        &self,
        event: &str,
        delivery_id: &str,
        body: &[u8],
    ) -> Result<(), IngestError> {
        let Some(observation) =
            decode_verified(event, delivery_id, body, self.app_id, GITHUB_ACTIONS)
                .map_err(|_| IngestError::Invalid)?
        else {
            return Ok(());
        };
        if observation.installation_id.get() != self.scope.repository.installation_id()
            || observation.repository_id.get() != self.scope.repository.repository_id()
        {
            return Ok(());
        }
        use record_github_pr_observation_request::Hint as Wire;
        let hint = match observation.hint {
            Hint::PullRequest { number } if number == self.scope.pull_request => {
                Wire::PrNumber(number.get())
            }
            Hint::PullRequest { .. } => return Ok(()),
            Hint::BranchMoved => Wire::BranchMoved(true),
            Hint::ValidationFinished { check_run_id } => {
                Wire::ValidationCheckRunId(check_run_id.get())
            }
            Hint::CheckRerequested { check_run_id } => {
                Wire::RerequestedCheckRunId(check_run_id.get())
            }
        };
        if !self
            .binding_is_live()
            .await
            .map_err(|_| IngestError::Unavailable)?
        {
            return Ok(());
        }
        let request = service_request(
            self.token(),
            forage_grpc::RecordGithubPrObservationRequest {
                delivery_id: observation.delivery_id.to_string(),
                installation_id: observation.installation_id.get(),
                repository_id: observation.repository_id.get(),
                hint: Some(hint),
            },
        )
        .map_err(|_| IngestError::Unavailable)?;
        let receipt = self
            .forest
            .github_pr_observation_client()
            .record_github_pr_observation(request)
            .await
            .map_err(|_| IngestError::Unavailable)?
            .into_inner();
        if receipt.recorded {
            tracing::info!(
                pr = self.scope.pull_request.get(),
                "recorded GitHub preview wake in Forest"
            );
        }
        Ok(())
    }

    fn token(&self) -> &str {
        self.forest
            .service_account_key()
            .expect("validated preview service account")
    }

    async fn binding_is_live(&self) -> anyhow::Result<bool> {
        let installation_id = self.scope.repository.installation_id() as i64;
        let Some((organisation, integration_id)) = self
            .integrations
            .get_github_installation_binding(installation_id)
            .await?
        else {
            return Ok(false);
        };
        if organisation != self.scope.organisation {
            return Ok(false);
        }
        let integration = self
            .integrations
            .get_integration(&organisation, &integration_id)
            .await?;
        Ok(integration.enabled
            && matches!(integration.config,
                IntegrationConfig::GitHub { installation_id: known, suspended: false, account_login, .. }
                    if known == installation_id && account_login.eq_ignore_ascii_case(self.scope.repository.owner())
            ))
    }

    async fn reconcile(&self) -> anyhow::Result<()> {
        if self
            .provider_not_before
            .lock()
            .expect("preview rate-limit lock")
            .is_some_and(|at| Instant::now() < at)
        {
            return Ok(());
        }
        let outcome = self.reconcile_once().await;
        if let Err(error) = &outcome
            && let Some(GitHubAnnotationError::RateLimited(limit)) = error.downcast_ref()
        {
            let unix_now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs();
            let reset_delay = limit
                .reset_unix_seconds
                .map_or(0, |reset| reset.saturating_sub(unix_now));
            let delay = Duration::from_secs(
                reset_delay
                    .max(limit.retry_after_seconds.unwrap_or_default())
                    .max(60),
            );
            *self
                .provider_not_before
                .lock()
                .expect("preview rate-limit lock") = Some(
                Instant::now()
                    .checked_add(delay)
                    .unwrap_or_else(|| Instant::now() + Duration::from_secs(86400)),
            );
        }
        outcome
    }

    async fn reconcile_once(&self) -> anyhow::Result<()> {
        // One session-level advisory lock per enrolled PR. No open SQL
        // transaction during GitHub I/O. A cancelled/dropped connection never
        // returns to the pool still holding the lock.
        let Some(mut writer) = self.db.try_acquire() else {
            return Ok(());
        };
        writer.close_on_drop();
        let lock_key = format!(
            "forage/github-pr-preview/{}/{}/{}/{}",
            self.scope.organisation,
            self.scope.repository.installation_id(),
            self.scope.repository.repository_id(),
            self.scope.pull_request
        );
        let owns: bool = sqlx::query_scalar("SELECT pg_try_advisory_lock(hashtextextended($1, 0))")
            .bind(lock_key)
            .fetch_one(&mut *writer)
            .await?;
        if !owns || !self.binding_is_live().await? {
            return Ok(());
        }
        let Some(target) = self
            .github
            .current_validation_target(&self.scope.repository, self.scope.pull_request)
            .await?
        else {
            return Ok(());
        };
        let ValidationRead::Available(status) = self
            .github
            .read_validation(&target, ValidationSpec { check_id: None })
            .await?
        else {
            return Ok(());
        };
        let rendered = render(&target, &AnnotationView::ValidationOnly(status))?;
        match self
            .github
            .upsert_guarded_pr_check(&target, &rendered, async || {
                let current = self
                    .github
                    .current_validation_target(&self.scope.repository, self.scope.pull_request)
                    .await?;
                Ok(current.as_ref() == Some(&target) && self.publication_consent().await?)
            })
            .await
        {
            Ok(_) => {}
            Err(GitHubAnnotationError::StalePublication) => return Ok(()),
            Err(error) => return Err(error.into()),
        }
        // Re-read the same-head validation observation after the sticky
        // comment lookup, then check local withdrawal immediately before
        // sending. GitHub cannot atomically condition an issue comment on a PR head.
        match self
            .github
            .upsert_guarded_pr_comment(&target, &rendered, async || {
                let latest = self
                    .github
                    .read_validation(&target, ValidationSpec::default())
                    .await?;
                Ok(latest == ValidationRead::Available(status)
                    && self.publication_consent().await?)
            })
            .await
        {
            Ok(_) | Err(GitHubAnnotationError::StalePublication) => Ok(()),
            Err(error) => Err(error.into()),
        }
    }

    async fn publication_consent(&self) -> Result<bool, GitHubAnnotationError> {
        self.binding_is_live().await.map_err(|_| {
            tracing::warn!("failed to check GitHub preview integration consent");
            GitHubAnnotationError::StalePublication
        })
    }
}

pub(crate) enum IngestError {
    Invalid,
    Unavailable,
}

pub(crate) struct PreviewWorker(pub Arc<Bot>);

impl Component for PreviewWorker {
    fn info(&self) -> ComponentInfo {
        "forage/github-pr-preview".into()
    }

    async fn run(&self, cancel: CancellationToken) -> Result<(), MadError> {
        let bot = &self.0;
        // The timer is a backstop, not an independent trigger. On startup it
        // cannot post until a scoped, signed-intake event reaches this listener.
        let observed = &AtomicBool::new(false);
        let stream = run_reconnecting(
            &bot.scope.organisation,
            SUBSCRIPTION.name,
            cancel.clone(),
            || {
                SUBSCRIPTION.consume(
                    &bot.forest,
                    bot.token(),
                    &bot.scope.organisation,
                    |event| async move {
                        if bot.scope.wants_event(&event) {
                            observed.store(true, Ordering::Relaxed);
                            bot.reconcile()
                                .await
                                .map_err(|_| "GitHub preview reconciliation failed".to_owned())?;
                            tracing::info!(
                                sequence = event.sequence,
                                pr = bot.scope.pull_request.get(),
                                "handled Forest GitHub preview wake"
                            );
                        }
                        Ok(())
                    },
                )
            },
        );
        let sweep = async {
            let interval = Duration::from_secs(60);
            let mut tick =
                tokio::time::interval_at(tokio::time::Instant::now() + interval, interval);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            while !cancel.is_cancelled() {
                tokio::select! {
                    _ = cancel.cancelled() => break,
                    _ = tick.tick() => {
                        if observed.load(Ordering::Relaxed) && bot.reconcile().await.is_err() {
                            tracing::warn!("GitHub preview reconciliation deferred");
                        }
                    }
                }
            }
        };
        tokio::join!(stream, sweep);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PILOT: &str = r#"{"organisation":"fixture","installation_id":13,"repository_id":93,"owner":"fixture-inc","repository":"demo","pull_request":59}"#;

    #[test]
    fn preview_enrolment_refuses_unsafe_scope() {
        assert!(parse_scope(PILOT).is_ok());
        assert!(parse_scope(&PILOT.replace("\"pull_request\":59", "\"pull_request\":0")).is_err());
        assert!(parse_scope(&PILOT.replace("\"fixture-inc\"", "\"fixture-inc/other\"")).is_err());
        assert!(parse_scope(&PILOT.replace("\"fixture\"", "\"foreign organisation\"")).is_err());
    }

    #[test]
    fn durable_wakes_cannot_retarget_the_configured_github_bot() {
        let scope = parse_scope(PILOT).unwrap();
        let event = forage_grpc::OrgEvent {
            organisation: "fixture".into(),
            resource_type: SUBSCRIPTION.resource_type.into(),
            action: "pull_request".into(),
            resource_id: "59".into(),
            metadata: [
                ("installation_id".into(), "13".into()),
                ("repository_id".into(), "93".into()),
            ]
            .into(),
            ..Default::default()
        };
        assert!(scope.wants_event(&event));
        assert!(!scope.wants_event(&forage_grpc::OrgEvent {
            resource_id: "60".into(),
            ..event.clone()
        }));
        assert!(!scope.wants_event(&forage_grpc::OrgEvent {
            organisation: "other".into(),
            ..event.clone()
        }));
        assert!(!scope.wants_event(&forage_grpc::OrgEvent {
            resource_type: "approval".into(),
            ..event.clone()
        }));
        let mut other_repo = event;
        other_repo
            .metadata
            .insert("repository_id".into(), "92".into());
        assert!(!scope.wants_event(&other_repo));
    }
}
