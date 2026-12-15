use std::sync::Arc;

use async_trait::async_trait;
use http::Extensions;
use tonic::Status;

use forest_domain::identity::Actor;

/// What a feature may ask about who is calling. The server implements it by delegating to
/// `grpc/authorize.rs` so the status codes, messages and App-token branches stay where they are.
///
/// The auth layer itself still lives in `forest-server`; this port goes when it moves into
/// `forest-infrastructure` (docs/architecture/layout.md), and the feature's `grpc.rs` calls stay as
/// they are.
#[async_trait]
pub trait AuthorizePort: Send + Sync {
    /// The actor the auth layer put on the request, or the same `unauthenticated` status
    /// `extract_actor` returns.
    fn actor(&self, extensions: &Extensions) -> Result<Actor, Status>;

    /// `require_policy_admin`: an App token is refused before the organisation admin check.
    async fn require_policy_admin(&self, actor: &Actor, organisation: &str) -> Result<(), Status>;

    /// Visibility changes require an organisation admin or service account, never an App token.
    async fn require_visibility_admin(
        &self,
        actor: &Actor,
        organisation: &str,
    ) -> Result<(), Status>;

    /// `require_org_access(.., OrgRole::Member)`.
    async fn require_org_member(&self, actor: &Actor, organisation: &str) -> Result<(), Status>;
}

#[derive(Clone)]
pub struct Authorizer(Arc<dyn AuthorizePort>);

impl Authorizer {
    pub fn new(port: impl AuthorizePort + 'static) -> Self {
        Self(Arc::new(port))
    }

    pub fn actor(&self, extensions: &Extensions) -> Result<Actor, Status> {
        self.0.actor(extensions)
    }

    pub async fn require_policy_admin(
        &self,
        actor: &Actor,
        organisation: &str,
    ) -> Result<(), Status> {
        self.0.require_policy_admin(actor, organisation).await
    }

    pub async fn require_visibility_admin(
        &self,
        actor: &Actor,
        organisation: &str,
    ) -> Result<(), Status> {
        self.0.require_visibility_admin(actor, organisation).await
    }

    pub async fn require_org_member(
        &self,
        actor: &Actor,
        organisation: &str,
    ) -> Result<(), Status> {
        self.0.require_org_member(actor, organisation).await
    }
}

pub fn audit_visibility_change(actor: &Actor, organisation: &str, target: &str, visibility: &str) {
    tracing::info!(
        target: "forest_server::grpc::authorize",
        actor = ?actor,
        organisation,
        target,
        visibility,
        "visibility changed"
    );
}
