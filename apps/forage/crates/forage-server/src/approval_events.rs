use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use forage_core::integrations::approvals::{
    APPROVAL_RESOURCE_TYPE, APPROVAL_SUBSCRIPTION, Approval, ApprovalHandler, ApprovalSource,
    Triage, triage,
};
use forage_core::integrations::{IntegrationConfig, IntegrationStore, IntegrationType};
use notmad::{Component, ComponentInfo, MadError};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::durable_subscription::{DurableSubscription, run_reconnecting};
use crate::forest_client::{GrpcForestClient, service_request};

const RECONCILE_INTERVAL: Duration = Duration::from_secs(60);

pub(crate) const APPROVAL_DURABLE_SUBSCRIPTION: DurableSubscription = DurableSubscription {
    name: APPROVAL_SUBSCRIPTION,
    resource_type: APPROVAL_RESOURCE_TYPE,
    from_latest: true,
};

/// `FORAGE_APPROVAL_DM_USERS`: the only Forest users an approval DM may
/// reach. Empty turns approval DMs off.
pub fn parse_dm_users(raw: &str) -> Result<HashSet<String>, String> {
    raw.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| {
            uuid::Uuid::parse_str(s)
                .map(|u| u.to_string())
                .map_err(|_| format!("'{s}' is not a Forest user id"))
        })
        .collect()
}

pub struct ForestApprovals {
    pub grpc: Arc<GrpcForestClient>,
    pub service_token: String,
}

#[async_trait::async_trait]
impl ApprovalSource for ForestApprovals {
    async fn get_approval(&self, organisation: &str, id: &str) -> Result<Option<Approval>, String> {
        let req = service_request(
            &self.service_token,
            forage_grpc::GetApprovalRequest {
                organisation: organisation.to_string(),
                id: id.to_string(),
            },
        )?;
        match self.grpc.approval_client().get_approval(req).await {
            Ok(resp) => Ok(resp.into_inner().approval.map(from_proto)),
            Err(status) if status.code() == tonic::Code::NotFound => Ok(None),
            Err(status) => Err(format!("get approval: {}", status.message())),
        }
    }
}

pub(crate) fn from_proto(a: forage_grpc::Approval) -> Approval {
    Approval {
        id: a.id,
        organisation: a.organisation,
        project: a.project,
        kind: a.kind,
        release_intent_id: a.release_intent_id,
        stage_id: a.stage_id,
        environment: a.environment,
        release_slug: a.release_slug,
        status: a.status,
        close_reason: a.close_reason,
        resolved_by: a.resolved_by,
        requested_at: a.requested_at,
        author_user_id: a.author_user_id,
        author_attribution: a.author_attribution,
    }
}

/// Reads approvals but sends nothing; the DM handler replaces it.
pub struct LoggedApprovals;

#[async_trait::async_trait]
impl ApprovalHandler for LoggedApprovals {
    async fn requested(&self, approval: &Approval) -> Result<(), String> {
        tracing::info!(org = %approval.organisation, approval = %approval.id, author = %approval.author_user_id, "approval requested; DMs are not sent yet");
        Ok(())
    }

    async fn resolved(&self, approval: &Approval) -> Result<(), String> {
        tracing::info!(org = %approval.organisation, approval = %approval.id, status = %approval.status, "approval resolved");
        Ok(())
    }
}

pub(crate) async fn handle_event(
    source: &dyn ApprovalSource,
    allowed: &HashSet<String>,
    handler: &dyn ApprovalHandler,
    organisation: &str,
    event: &forage_grpc::OrgEvent,
) -> Result<(), String> {
    let triaged = triage(
        source,
        allowed,
        organisation,
        &event.resource_type,
        &event.action,
        &event.resource_id,
        chrono::Utc::now(),
    )
    .await?;
    match triaged {
        Triage::Requested(approval) => handler.requested(&approval).await,
        Triage::Resolved(approval) => handler.resolved(&approval).await,
        Triage::Skipped(reason) => {
            tracing::info!(org = %organisation, approval = %event.resource_id, action = %event.action, ?reason, "approval event skipped");
            Ok(())
        }
    }
}

/// Organisations a Slack bot can DM in: those with an enabled Slack
/// integration that has a team and a token.
pub(crate) fn slack_organisations(
    integrations: impl IntoIterator<Item = forage_core::integrations::Integration>,
) -> HashSet<String> {
    integrations
        .into_iter()
        .filter(|i| i.enabled)
        .filter(|i| {
            matches!(&i.config, IntegrationConfig::Slack { team_id, access_token, .. }
                if !team_id.is_empty() && !access_token.is_empty())
        })
        .map(|i| i.organisation)
        .collect()
}

pub struct ApprovalIngester {
    pub grpc: Arc<GrpcForestClient>,
    pub service_token: String,
    pub store: Arc<dyn IntegrationStore>,
    pub handler: Arc<dyn ApprovalHandler>,
    pub allowed: Arc<HashSet<String>>,
}

impl Component for ApprovalIngester {
    fn info(&self) -> ComponentInfo {
        "forage/approval-ingester".into()
    }

    async fn run(&self, cancellation_token: CancellationToken) -> Result<(), MadError> {
        let source: Arc<dyn ApprovalSource> = Arc::new(ForestApprovals {
            grpc: self.grpc.clone(),
            service_token: self.service_token.clone(),
        });
        let mut running: HashMap<String, JoinHandle<()>> = HashMap::new();
        let mut tick = tokio::time::interval(RECONCILE_INTERVAL);
        loop {
            tokio::select! {
                _ = cancellation_token.cancelled() => break,
                _ = tick.tick() => {}
            }
            let wanted = match self
                .store
                .list_integrations_of_type(IntegrationType::Slack)
                .await
            {
                Ok(integrations) => slack_organisations(integrations),
                Err(e) => {
                    tracing::warn!(error = %e, "listing Slack integrations for approval DMs failed");
                    continue;
                }
            };
            running.retain(|org, handle| {
                let keep = wanted.contains(org) && !handle.is_finished();
                if !keep {
                    handle.abort();
                }
                keep
            });
            for org in wanted {
                if running.contains_key(&org) {
                    continue;
                }
                let worker = OrgApprovals {
                    grpc: self.grpc.clone(),
                    service_token: self.service_token.clone(),
                    source: source.clone(),
                    handler: self.handler.clone(),
                    allowed: self.allowed.clone(),
                    organisation: org.clone(),
                };
                let token = cancellation_token.child_token();
                running.insert(org, tokio::spawn(async move { worker.run(token).await }));
            }
        }
        for (_, handle) in running {
            handle.abort();
        }
        Ok(())
    }
}

struct OrgApprovals {
    grpc: Arc<GrpcForestClient>,
    service_token: String,
    source: Arc<dyn ApprovalSource>,
    handler: Arc<dyn ApprovalHandler>,
    allowed: Arc<HashSet<String>>,
    organisation: String,
}

impl OrgApprovals {
    async fn run(&self, cancel: CancellationToken) {
        run_reconnecting(&self.organisation, APPROVAL_SUBSCRIPTION, cancel, || {
            APPROVAL_DURABLE_SUBSCRIPTION.consume(
                &self.grpc,
                &self.service_token,
                &self.organisation,
                |event| async move {
                    handle_event(
                        self.source.as_ref(),
                        &self.allowed,
                        self.handler.as_ref(),
                        &self.organisation,
                        &event,
                    )
                    .await
                },
            )
        })
        .await
    }
}

#[cfg(test)]
#[path = "tests/approval_events_tests.rs"]
mod tests;
