use std::sync::Arc;

use async_trait::async_trait;
use http::Extensions;
use tonic::Status;
use uuid::Uuid;

use forest_domain::identity::Actor;

pub const SCOPE_COMPONENTS_PUBLISH: &str = "components:publish";

pub type AuthorizationResult = Result<(), Status>;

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

    /// `unauthenticated_actor(request).require_authenticated()?`: the `authentication required`
    /// status when no actor is present.
    fn require_authenticated(&self, extensions: &Extensions) -> Result<(), Status>;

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

    async fn require_artifact_access(&self, actor: &Actor, artifact: Uuid) -> Result<(), Status>;

    async fn require_intent_access(&self, actor: &Actor, intent_id: Uuid) -> Result<(), Status>;

    async fn require_intent_in_project(
        &self,
        intent_id: Uuid,
        organisation: &str,
        project: &str,
    ) -> Result<(), Status>;

    async fn require_component_read(
        &self,
        actor: &Actor,
        organisation: &str,
        name: &str,
    ) -> Result<(), Status>;

    async fn require_org_read(&self, actor: &Actor, organisation: &str) -> Result<(), Status>;

    async fn component_is_public(&self, organisation: &str, name: &str) -> Result<bool, Status>;

    /// App tokens may only read notifications from their own organisation.
    async fn require_notification_organisation(
        &self,
        actor: Option<&Actor>,
        requested: Option<String>,
    ) -> Result<Option<String>, Status>;

    /// `require_subscription_name_access`: a `forage-` name is reserved for the service account.
    fn require_subscription_name_access(&self, actor: &Actor, name: &str) -> Result<(), Status>;

    /// `require_org_access(.., OrgRole::Admin)`.
    async fn require_org_admin(&self, actor: &Actor, organisation: &str) -> Result<(), Status>;

    /// Refuses everything but a service-account actor.
    async fn require_service_account(&self, actor: &Actor) -> Result<(), Status>;

    async fn require_org_member_by_id(&self, actor: &Actor, id: Uuid) -> Result<(), Status>;
    async fn require_org_admin_by_id(&self, actor: &Actor, id: Uuid) -> Result<(), Status>;
    async fn can_change_visibility(
        &self,
        actor: &Actor,
        organisation: &str,
    ) -> Result<bool, Status>;

    fn claims_user(&self, extensions: &Extensions) -> Result<Uuid, Status>;
    fn has_user_session(&self, extensions: &Extensions) -> bool;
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

    pub fn optional_actor(&self, extensions: &Extensions) -> Option<Actor> {
        extensions.get::<Actor>().cloned()
    }

    pub async fn require_component_read(
        &self,
        actor: &Actor,
        organisation: &str,
        name: &str,
    ) -> Result<(), Status> {
        self.0
            .require_component_read(actor, organisation, name)
            .await
    }

    pub async fn require_component_publish(
        &self,
        actor: &Actor,
        organisation: &str,
    ) -> AuthorizationResult {
        self.require_org_member(actor, organisation).await?;
        require_component_publish_scope(actor)
    }

    pub async fn require_org_read(&self, actor: &Actor, organisation: &str) -> Result<(), Status> {
        self.0.require_org_read(actor, organisation).await
    }

    pub async fn component_is_public(
        &self,
        organisation: &str,
        name: &str,
    ) -> Result<bool, Status> {
        self.0.component_is_public(organisation, name).await
    }

    pub fn require_authenticated(&self, extensions: &Extensions) -> Result<(), Status> {
        self.0.require_authenticated(extensions)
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

    pub fn require_subscription_name_access(
        &self,
        actor: &Actor,
        name: &str,
    ) -> Result<(), Status> {
        self.0.require_subscription_name_access(actor, name)
    }

    pub async fn require_artifact_access(
        &self,
        actor: &Actor,
        artifact: Uuid,
    ) -> Result<(), Status> {
        self.0.require_artifact_access(actor, artifact).await
    }

    pub async fn require_intent_access(
        &self,
        actor: &Actor,
        intent_id: Uuid,
    ) -> Result<(), Status> {
        self.0.require_intent_access(actor, intent_id).await
    }

    pub async fn require_intent_in_project(
        &self,
        intent_id: Uuid,
        organisation: &str,
        project: &str,
    ) -> Result<(), Status> {
        self.0
            .require_intent_in_project(intent_id, organisation, project)
            .await
    }

    pub async fn require_org_admin(&self, actor: &Actor, organisation: &str) -> Result<(), Status> {
        self.0.require_org_admin(actor, organisation).await
    }

    pub async fn require_service_account(&self, actor: &Actor) -> Result<(), Status> {
        self.0.require_service_account(actor).await
    }

    pub async fn require_org_member_by_id(&self, actor: &Actor, id: Uuid) -> Result<(), Status> {
        self.0.require_org_member_by_id(actor, id).await
    }

    pub async fn require_org_admin_by_id(&self, actor: &Actor, id: Uuid) -> Result<(), Status> {
        self.0.require_org_admin_by_id(actor, id).await
    }

    pub async fn can_change_visibility(
        &self,
        actor: &Actor,
        organisation: &str,
    ) -> Result<bool, Status> {
        self.0.can_change_visibility(actor, organisation).await
    }

    pub fn require_domain_user(
        &self,
        actor: &Actor,
        refusal: &'static str,
    ) -> Result<Uuid, Status> {
        match actor {
            Actor::User { user_id } => Ok(*user_id),
            _ => Err(Status::permission_denied(refusal)),
        }
    }

    pub fn require_app_user(&self, actor: &Actor) -> Result<Uuid, Status> {
        self.require_domain_user(actor, "only users can manage apps")
    }

    pub fn has_user_session(&self, extensions: &Extensions) -> bool {
        self.0.has_user_session(extensions)
    }

    pub async fn require_app_admin_session(
        &self,
        has_session: bool,
        actor: &Actor,
        org_id: Uuid,
    ) -> Result<(), Status> {
        if !has_session {
            return Err(Status::permission_denied(
                "an app that may issue assertions is managed from a signed-in session, not a token",
            ));
        }
        self.require_org_admin_by_id(actor, org_id).await
    }

    pub fn user_claims(&self) -> UserClaimsAuthorizer {
        UserClaimsAuthorizer(self.0.clone())
    }

    pub async fn require_notification_organisation(
        &self,
        actor: Option<&Actor>,
        requested: Option<String>,
    ) -> Result<Option<String>, Status> {
        self.0
            .require_notification_organisation(actor, requested)
            .await
    }

    pub fn notification_preference_owner(&self, extensions: &Extensions) -> Result<Uuid, Status> {
        // Unlike the notification feed, preferences use the claims identity when both are present.
        if self.has_user_session(extensions) {
            return self.0.claims_user(extensions);
        }
        self.actor(extensions)
            .map(|actor| actor.actor_id())
            .map_err(|_| Status::unauthenticated("missing auth context"))
    }
}

/// Legacy user RPCs require `AppClaims` from a verified user access token.
/// A PAT supplies an actor without those claims and receives `missing auth context`.
#[derive(Clone)]
pub struct UserClaimsAuthorizer(Arc<dyn AuthorizePort>);

impl UserClaimsAuthorizer {
    pub fn actor(&self, extensions: &Extensions) -> Result<Uuid, Status> {
        self.0.claims_user(extensions)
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

fn require_component_publish_scope(actor: &Actor) -> Result<(), Status> {
    if let Actor::App {
        scopes: Some(scopes),
        ..
    } = actor
        && !scopes.iter().any(|scope| scope == SCOPE_COMPONENTS_PUBLISH)
    {
        return Err(Status::permission_denied(format!(
            "token lacks the {SCOPE_COMPONENTS_PUBLISH} scope"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod component_publish_scope_tests {
    use super::{Actor, SCOPE_COMPONENTS_PUBLISH, require_component_publish_scope};
    use uuid::Uuid;

    fn app(scopes: Option<Vec<&str>>) -> Actor {
        Actor::App {
            app_id: Uuid::now_v7(),
            organisation_id: Uuid::now_v7(),
            scopes: scopes.map(|s| s.into_iter().map(str::to_owned).collect()),
        }
    }

    #[test]
    fn a_client_token_without_the_publish_grant_cannot_change_the_registry() {
        let err = require_component_publish_scope(&app(Some(vec!["directory:read"]))).unwrap_err();
        assert_eq!(err.code(), tonic::Code::PermissionDenied);
    }

    #[test]
    fn a_client_token_with_no_scopes_at_all_cannot_change_the_registry() {
        assert!(require_component_publish_scope(&app(Some(vec![]))).is_err());
    }

    #[test]
    fn a_client_token_with_the_publish_grant_can() {
        assert!(
            require_component_publish_scope(&app(Some(vec![
                "directory:read",
                SCOPE_COMPONENTS_PUBLISH
            ])))
            .is_ok()
        );
    }

    #[test]
    fn a_legacy_app_token_keeps_its_access() {
        assert!(require_component_publish_scope(&app(None)).is_ok());
    }
}
