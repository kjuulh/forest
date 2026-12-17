use forest_infrastructure::runtime::authorize::AuthorizePort;
use sqlx::PgPool;
use uuid::Uuid;

use crate::actor::Actor;

#[derive(Debug, Clone, Copy)]
pub enum OrgRole {
    Member,
    Admin,
}

#[allow(dead_code)]
pub struct AuthzContext {
    pub actor: Actor,
    pub organisation_id: Uuid,
}

pub fn extract_actor(request: &tonic::Request<impl std::any::Any>) -> Result<Actor, tonic::Status> {
    actor_from_extensions(request.extensions())
}

/// The same lookup on bare extensions, for the `AuthorizePort` a feature holds: gRPC metadata is
/// only one way to arrive at a request.
pub fn actor_from_extensions(extensions: &http::Extensions) -> Result<Actor, tonic::Status> {
    extensions
        .get::<Actor>()
        .cloned()
        .ok_or_else(|| tonic::Status::unauthenticated("missing actor"))
}

#[derive(Debug)]
#[must_use = "extract an UnauthenticatedActor only to use it — call .require_authenticated()"]
pub struct UnauthenticatedActor(Option<Actor>);

impl UnauthenticatedActor {
    pub fn require_authenticated(self) -> Result<AuthenticatedActor, tonic::Status> {
        self.0
            .map(AuthenticatedActor)
            .ok_or_else(|| tonic::Status::unauthenticated("authentication required"))
    }
}

#[derive(Debug)]
#[must_use = "extract an AuthenticatedActor only to use it — call a require_* method or into_actor"]
pub struct AuthenticatedActor(Actor);

impl AuthenticatedActor {
    pub fn require_user_self_or_service_account(
        self,
        target_user_id: Uuid,
    ) -> Result<Actor, tonic::Status> {
        match self.0 {
            Actor::User { user_id } if user_id == target_user_id => Ok(self.0),
            Actor::ServiceAccount { .. } => Ok(self.0),
            _ => Err(tonic::Status::permission_denied(
                "operation restricted to the target user",
            )),
        }
    }

    pub fn require_service_account(self) -> Result<Actor, tonic::Status> {
        match self.0 {
            Actor::ServiceAccount { .. } => Ok(self.0),
            _ => Err(tonic::Status::permission_denied(
                "this operation requires service account authentication",
            )),
        }
    }

    pub fn require_user_self(self, target_user_id: Uuid) -> Result<Actor, tonic::Status> {
        match self.0 {
            Actor::User { user_id } if user_id == target_user_id => Ok(self.0),
            _ => Err(tonic::Status::permission_denied(
                "operation restricted to the target user",
            )),
        }
    }

    pub fn into_actor(self) -> Actor {
        self.0
    }
}

pub fn unauthenticated_actor<T>(request: &tonic::Request<T>) -> UnauthenticatedActor {
    UnauthenticatedActor(request.extensions().get::<Actor>().cloned())
}

pub async fn require_org_access(
    db: &PgPool,
    actor: &Actor,
    organisation_name: &str,
    required_role: OrgRole,
) -> Result<AuthzContext, tonic::Status> {
    let org = sqlx::query_scalar!(
        "SELECT id FROM organisations WHERE name = $1",
        organisation_name
    )
    .fetch_optional(db)
    .await
    .map_err(|e| {
        tracing::error!("authz: failed to resolve organisation: {e}");
        tonic::Status::internal("failed to resolve organisation")
    })?
    .ok_or_else(|| tonic::Status::not_found("organisation not found"))?;

    check_org_access(db, actor, org, required_role).await
}

pub async fn require_org_access_by_id(
    db: &PgPool,
    actor: &Actor,
    organisation_id: Uuid,
    required_role: OrgRole,
) -> Result<AuthzContext, tonic::Status> {
    check_org_access(db, actor, organisation_id, required_role).await
}

pub async fn require_project_access(
    db: &PgPool,
    actor: &Actor,
    project: &forest_grpc_interface::Project,
    required_role: OrgRole,
) -> Result<AuthzContext, tonic::Status> {
    require_org_access(db, actor, &project.organisation, required_role).await
}

/// Read access to a published component, as a consumer resolving a dependency.
///
/// Members of the owning organisation may read anything it publishes. Anyone
/// authenticated may read a component when its project or its organisation is
/// `public`; every other component stays refused to non-members. Writes never
/// come through here: they keep requiring membership.
pub async fn require_component_read(
    db: &PgPool,
    actor: &Actor,
    organisation: &str,
    name: &str,
) -> Result<(), tonic::Status> {
    let denied = match require_org_access(db, actor, organisation, OrgRole::Member).await {
        Ok(_) => return Ok(()),
        Err(status) if status.code() == tonic::Code::PermissionDenied => status,
        Err(status) => return Err(status),
    };

    if component_is_public(db, organisation, name).await? {
        Ok(())
    } else {
        Err(denied)
    }
}

/// Read access to an organisation's published component listing: its members,
/// or anyone authenticated when the organisation is `public`.
pub async fn require_org_read(
    db: &PgPool,
    actor: &Actor,
    organisation: &str,
) -> Result<(), tonic::Status> {
    let denied = match require_org_access(db, actor, organisation, OrgRole::Member).await {
        Ok(_) => return Ok(()),
        Err(status) if status.code() == tonic::Code::PermissionDenied => status,
        Err(status) => return Err(status),
    };

    if org_is_public(db, organisation).await? {
        Ok(())
    } else {
        Err(denied)
    }
}

/// Who may change what non-members can read: a human admin of the organisation
/// or a service account. App tokens never may, whatever their scope: any
/// member can mint one, so honouring them would let a plain member, or a
/// leaked CI publish token, open the organisation's components to everyone.
pub async fn require_visibility_admin(
    db: &PgPool,
    actor: &Actor,
    organisation: &str,
) -> Result<(), tonic::Status> {
    if let Actor::App { .. } = actor {
        return Err(tonic::Status::permission_denied(
            "changing visibility needs an organisation admin, not an app token",
        ));
    }
    require_org_access(db, actor, organisation, OrgRole::Admin).await?;
    Ok(())
}

/// Who may publish or retire an organisation's release-decision policies: a
/// human admin or a service account, never an app token. Any member can mint
/// one, and these policies may decide whether that member's release is
/// approved.
pub async fn require_policy_admin(
    db: &PgPool,
    actor: &Actor,
    organisation: &str,
) -> Result<(), tonic::Status> {
    if let Actor::App { .. } = actor {
        return Err(tonic::Status::permission_denied(
            "changing release-decision policies needs an organisation admin, not an app token",
        ));
    }
    require_org_access(db, actor, organisation, OrgRole::Admin).await?;
    Ok(())
}

pub async fn can_change_visibility(
    db: &PgPool,
    actor: &Actor,
    organisation: &str,
) -> Result<bool, tonic::Status> {
    match require_visibility_admin(db, actor, organisation).await {
        Ok(()) => Ok(true),
        Err(status) if status.code() == tonic::Code::PermissionDenied => Ok(false),
        Err(status) => Err(status),
    }
}

pub async fn component_is_public(
    db: &PgPool,
    organisation: &str,
    name: &str,
) -> Result<bool, tonic::Status> {
    sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(
            SELECT 1 FROM projects p
            WHERE p.organisation = $1 AND p.project = $2 AND p.visibility = 'public'
        ) OR EXISTS(
            SELECT 1 FROM organisations o WHERE o.name = $1 AND o.visibility = 'public'
        )",
    )
    .bind(organisation)
    .bind(name)
    .fetch_one(db)
    .await
    .map_err(|e| {
        tracing::error!("authz: failed to check component visibility: {e}");
        tonic::Status::internal("failed to check component visibility")
    })
}

async fn org_is_public(db: &PgPool, organisation: &str) -> Result<bool, tonic::Status> {
    sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(SELECT 1 FROM organisations o WHERE o.name = $1 AND o.visibility = 'public')",
    )
    .bind(organisation)
    .fetch_one(db)
    .await
    .map_err(|e| {
        tracing::error!("authz: failed to check organisation visibility: {e}");
        tonic::Status::internal("failed to check organisation visibility")
    })
}

async fn check_org_access(
    db: &PgPool,
    actor: &Actor,
    organisation_id: Uuid,
    required_role: OrgRole,
) -> Result<AuthzContext, tonic::Status> {
    match actor {
        Actor::ServiceAccount { .. } => Ok(AuthzContext {
            actor: actor.clone(),
            organisation_id,
        }),
        Actor::App {
            organisation_id: app_org_id,
            ..
        } => {
            if *app_org_id != organisation_id {
                return Err(tonic::Status::permission_denied(
                    "app is not scoped to this organisation",
                ));
            }
            Ok(AuthzContext {
                actor: actor.clone(),
                organisation_id,
            })
        }
        Actor::User { user_id } => {
            let member = sqlx::query_scalar!(
                "SELECT role FROM organisation_members WHERE organisation_id = $1 AND user_id = $2",
                organisation_id,
                user_id,
            )
            .fetch_optional(db)
            .await
            .map_err(|e| {
                tracing::error!("authz: failed to check membership: {e}");
                tonic::Status::internal("failed to check membership")
            })?
            .ok_or_else(|| tonic::Status::permission_denied("not a member of this organisation"))?;

            if let OrgRole::Admin = required_role
                && member != "admin"
            {
                return Err(tonic::Status::permission_denied("admin access required"));
            }

            Ok(AuthzContext {
                actor: actor.clone(),
                organisation_id,
            })
        }
    }
}

/// The organisation filter a notification read may use. An app token reads
/// only its own organisation's notifications, whatever it asks for; naming
/// another organisation is PERMISSION_DENIED. Users are already limited to
/// their own releases and service accounts read every organisation, so their
/// filter passes through.
pub async fn notification_organisation(
    db: &PgPool,
    actor: Option<&Actor>,
    requested: Option<String>,
) -> Result<Option<String>, tonic::Status> {
    let Some(Actor::App {
        organisation_id, ..
    }) = actor
    else {
        return Ok(requested);
    };
    let own: String = sqlx::query_scalar("SELECT name FROM organisations WHERE id = $1")
        .bind(organisation_id)
        .fetch_optional(db)
        .await
        .map_err(|e| {
            tracing::error!("authz: resolve app organisation failed: {e}");
            tonic::Status::internal("authorization lookup failed")
        })?
        .ok_or_else(|| {
            tonic::Status::permission_denied("app is not scoped to this organisation")
        })?;
    match requested {
        Some(other) if other != own => Err(tonic::Status::permission_denied(
            "app is not scoped to this organisation",
        )),
        _ => Ok(Some(own)),
    }
}

/// A remote runner is handed release tokens and destination credentials for
/// every organisation, so registering one needs the configured runner token
/// (`FOREST_RUNNER_TOKEN`). Without one configured, every registration is
/// refused and releases stay with the in-process executor.
pub fn require_runner_token(
    expected_hash: Option<&[u8]>,
    metadata: &tonic::metadata::MetadataMap,
) -> Result<(), tonic::Status> {
    use sha2::Digest;

    let Some(expected) = expected_hash else {
        return Err(tonic::Status::permission_denied(
            "runner registration is disabled on this server",
        ));
    };
    let presented = metadata
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .ok_or_else(|| tonic::Status::unauthenticated("missing runner token"))?;
    let digest = sha2::Sha256::digest(presented.as_bytes());
    let matches = digest.len() == expected.len()
        && digest
            .iter()
            .zip(expected)
            .fold(0u8, |acc, (a, b)| acc | (a ^ b))
            == 0;
    if matches {
        Ok(())
    } else {
        Err(tonic::Status::unauthenticated("invalid runner token"))
    }
}

pub async fn require_intent_access(
    db: &sqlx::PgPool,
    actor: &crate::actor::Actor,
    release_intent_id: Uuid,
) -> Result<(), tonic::Status> {
    let org = sqlx::query_scalar!(
        "SELECT p.organisation FROM release_intents ri
         JOIN projects p ON p.id = ri.project_id
         WHERE ri.id = $1",
        release_intent_id,
    )
    .fetch_optional(db)
    .await
    .map_err(|e| {
        tracing::error!("authz: resolve intent org failed: {e}");
        tonic::Status::internal("authorization lookup failed")
    })?
    .ok_or_else(|| tonic::Status::not_found("release intent not found"))?;

    require_org_access(db, actor, &org, OrgRole::Member).await?;
    Ok(())
}

/// Requires the intent to belong to the named project. Access to a project
/// says nothing about an intent id the caller supplied: an intent elsewhere
/// is PERMISSION_DENIED, an unknown one NOT_FOUND.
pub async fn require_intent_in_project(
    db: &sqlx::PgPool,
    release_intent_id: Uuid,
    organisation: &str,
    project: &str,
) -> Result<(), tonic::Status> {
    let owner: Option<(String, String)> = sqlx::query_as(
        "SELECT p.organisation, p.project FROM release_intents ri
         JOIN projects p ON p.id = ri.project_id
         WHERE ri.id = $1",
    )
    .bind(release_intent_id)
    .fetch_optional(db)
    .await
    .map_err(|e| {
        tracing::error!("authz: resolve intent project failed: {e}");
        tonic::Status::internal("authorization lookup failed")
    })?;
    match owner {
        None => Err(tonic::Status::not_found("release intent not found")),
        Some((org, proj)) if org == organisation && proj == project => Ok(()),
        Some(_) => Err(tonic::Status::permission_denied(
            "release intent belongs to another project",
        )),
    }
}

/// An artifact belongs to the organisations whose projects annotated it. One
/// that was never annotated has no owner yet, so only a service account may
/// read it.
pub async fn require_artifact_access(
    db: &sqlx::PgPool,
    actor: &crate::actor::Actor,
    artifact_id: Uuid,
) -> Result<(), tonic::Status> {
    if matches!(actor, crate::actor::Actor::ServiceAccount { .. }) {
        return Ok(());
    }

    let orgs = artifact_organisations(db, artifact_id).await?;

    let mut denied = tonic::Status::not_found("artifact not found");
    for org in orgs {
        match require_org_access(db, actor, &org, OrgRole::Member).await {
            Ok(_) => return Ok(()),
            Err(e) => denied = e,
        }
    }
    Err(denied)
}

pub async fn require_artifact_annotatable(
    db: &sqlx::PgPool,
    artifact_id: Uuid,
    organisation: &str,
) -> Result<(), tonic::Status> {
    let owners = artifact_organisations(db, artifact_id).await?;
    if owners.is_empty() || owners.iter().any(|owner| owner == organisation) {
        return Ok(());
    }
    Err(tonic::Status::permission_denied(
        "artifact belongs to another organisation",
    ))
}

/// Requires Member access to every organisation that annotated the artifact,
/// not just one: the release path picks any of its annotations. An artifact
/// nobody annotated is NOT_FOUND.
pub async fn require_artifact_release(
    db: &sqlx::PgPool,
    actor: &crate::actor::Actor,
    artifact_id: Uuid,
) -> Result<(), tonic::Status> {
    let owners = artifact_organisations(db, artifact_id).await?;
    if owners.is_empty() {
        return Err(tonic::Status::not_found("artifact not found"));
    }
    for owner in owners {
        match require_org_access(db, actor, &owner, OrgRole::Member).await {
            Ok(_) => {}
            Err(e) if e.code() == tonic::Code::PermissionDenied => {
                return Err(tonic::Status::permission_denied(
                    "artifact belongs to another organisation",
                ));
            }
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

async fn artifact_organisations(
    db: &sqlx::PgPool,
    artifact_id: Uuid,
) -> Result<Vec<String>, tonic::Status> {
    sqlx::query_scalar!(
        "SELECT DISTINCT p.organisation FROM annotations a
         JOIN projects p ON p.id = a.project_id
         WHERE a.artifact_id = $1",
        artifact_id,
    )
    .fetch_all(db)
    .await
    .map_err(|e| {
        tracing::error!("authz: resolve artifact org failed: {e}");
        tonic::Status::internal("authorization lookup failed")
    })
}

#[cfg(test)]
mod typed_gate_tests {
    use super::{AuthenticatedActor, UnauthenticatedActor};
    use crate::actor::Actor;
    use uuid::Uuid;

    fn user(id: Uuid) -> AuthenticatedActor {
        UnauthenticatedActor(Some(Actor::User { user_id: id }))
            .require_authenticated()
            .expect("user actor is authenticated")
    }
    fn service_account() -> AuthenticatedActor {
        UnauthenticatedActor(Some(Actor::ServiceAccount {
            service_account_id: Uuid::now_v7(),
        }))
        .require_authenticated()
        .expect("service account is authenticated")
    }
    fn app() -> AuthenticatedActor {
        UnauthenticatedActor(Some(Actor::App {
            app_id: Uuid::now_v7(),
            organisation_id: Uuid::now_v7(),
            scopes: None,
        }))
        .require_authenticated()
        .expect("app is authenticated")
    }

    #[test]
    fn require_authenticated_passes_when_actor_present() {
        let id = Uuid::now_v7();
        let unauth = UnauthenticatedActor(Some(Actor::User { user_id: id }));
        assert!(unauth.require_authenticated().is_ok());
    }

    #[test]
    fn require_authenticated_returns_401_when_missing() {
        let unauth = UnauthenticatedActor(None);
        let err = unauth.require_authenticated().unwrap_err();
        assert_eq!(err.code(), tonic::Code::Unauthenticated);
    }

    #[test]
    fn user_self_or_sa_allows_user_matching_target() {
        let id = Uuid::now_v7();
        assert!(user(id).require_user_self_or_service_account(id).is_ok());
    }

    #[test]
    fn user_self_or_sa_denies_user_with_other_target() {
        let me = Uuid::now_v7();
        let target = Uuid::now_v7();
        let err = user(me)
            .require_user_self_or_service_account(target)
            .unwrap_err();
        assert_eq!(err.code(), tonic::Code::PermissionDenied);
    }

    #[test]
    fn user_self_or_sa_allows_service_account_for_any_target() {
        let target = Uuid::now_v7();
        assert!(
            service_account()
                .require_user_self_or_service_account(target)
                .is_ok()
        );
    }

    #[test]
    fn user_self_or_sa_denies_app_actor() {
        let target = Uuid::now_v7();
        assert!(app().require_user_self_or_service_account(target).is_err());
    }

    #[test]
    fn require_user_self_denies_service_account() {
        let target = Uuid::now_v7();
        let err = service_account().require_user_self(target).unwrap_err();
        assert_eq!(err.code(), tonic::Code::PermissionDenied);
    }

    #[test]
    fn require_service_account_denies_user() {
        let id = Uuid::now_v7();
        let err = user(id).require_service_account().unwrap_err();
        assert_eq!(err.code(), tonic::Code::PermissionDenied);
    }

    #[test]
    fn into_actor_escape_hatch_returns_inner() {
        let id = Uuid::now_v7();
        match user(id).into_actor() {
            Actor::User { user_id } => assert_eq!(user_id, id),
            _ => panic!("expected User variant"),
        }
    }
}

#[cfg(test)]
mod runner_token_tests {
    use sha2::Digest;

    use super::require_runner_token;

    fn presenting(token: Option<&str>) -> tonic::metadata::MetadataMap {
        let mut metadata = tonic::metadata::MetadataMap::new();
        if let Some(token) = token {
            metadata.insert("authorization", format!("Bearer {token}").parse().unwrap());
        }
        metadata
    }

    fn hash(token: &str) -> Vec<u8> {
        sha2::Sha256::digest(token.as_bytes()).to_vec()
    }

    #[test]
    fn a_server_without_a_runner_token_refuses_every_runner() {
        let err = require_runner_token(None, &presenting(Some("anything"))).unwrap_err();
        assert_eq!(err.code(), tonic::Code::PermissionDenied);
    }

    #[test]
    fn a_runner_without_a_token_is_unauthenticated() {
        let err = require_runner_token(Some(&hash("secret")), &presenting(None)).unwrap_err();
        assert_eq!(err.code(), tonic::Code::Unauthenticated);
    }

    #[test]
    fn a_wrong_runner_token_is_unauthenticated() {
        let err =
            require_runner_token(Some(&hash("secret")), &presenting(Some("guess"))).unwrap_err();
        assert_eq!(err.code(), tonic::Code::Unauthenticated);
    }

    #[test]
    fn the_configured_runner_token_registers() {
        require_runner_token(Some(&hash("secret")), &presenting(Some("secret"))).unwrap();
    }
}

/// Subscription names Forest's own services own. Only the service account may
/// create, change, read or acknowledge them, so an organisation member cannot
/// pre-create, pause or drain the feed Forage delivers integrations from.
pub const RESERVED_SUBSCRIPTION_PREFIX: &str = "forage-";

pub fn require_subscription_name_access(actor: &Actor, name: &str) -> Result<(), tonic::Status> {
    if name.starts_with(RESERVED_SUBSCRIPTION_PREFIX)
        && !matches!(actor, Actor::ServiceAccount { .. })
    {
        return Err(tonic::Status::permission_denied(format!(
            "subscription names starting with '{RESERVED_SUBSCRIPTION_PREFIX}' are reserved for Forest"
        )));
    }
    Ok(())
}

/// This file, behind the port a feature holds.
///
/// Every call delegates, so the status codes, the messages, the App-token branch and the
/// `require_org_access` order are the ones above. The auth layer itself still lives here; it moves
/// into `forest-infrastructure` (docs/architecture/layout.md), and then this implementation moves in
/// beside it and the port is dropped.
pub(crate) struct ServerAuthorizer {
    db: PgPool,
}

impl ServerAuthorizer {
    pub(crate) fn new(db: PgPool) -> Self {
        Self { db }
    }
}

#[async_trait::async_trait]
impl AuthorizePort for ServerAuthorizer {
    async fn require_intent_access(
        &self,
        actor: &Actor,
        intent_id: Uuid,
    ) -> Result<(), tonic::Status> {
        require_intent_access(&self.db, actor, intent_id).await
    }

    async fn require_intent_in_project(
        &self,
        intent_id: Uuid,
        organisation: &str,
        project: &str,
    ) -> Result<(), tonic::Status> {
        require_intent_in_project(&self.db, intent_id, organisation, project).await
    }

    async fn require_artifact_access(
        &self,
        actor: &Actor,
        artifact: Uuid,
    ) -> Result<(), tonic::Status> {
        require_artifact_access(&self.db, actor, artifact).await
    }

    fn actor(&self, extensions: &http::Extensions) -> Result<Actor, tonic::Status> {
        actor_from_extensions(extensions)
    }

    async fn require_component_read(
        &self,
        actor: &Actor,
        organisation: &str,
        name: &str,
    ) -> Result<(), tonic::Status> {
        require_component_read(&self.db, actor, organisation, name).await
    }

    async fn require_org_read(
        &self,
        actor: &Actor,
        organisation: &str,
    ) -> Result<(), tonic::Status> {
        require_org_read(&self.db, actor, organisation).await
    }

    async fn component_is_public(
        &self,
        organisation: &str,
        name: &str,
    ) -> Result<bool, tonic::Status> {
        component_is_public(&self.db, organisation, name).await
    }

    fn require_authenticated(&self, extensions: &http::Extensions) -> Result<(), tonic::Status> {
        UnauthenticatedActor(extensions.get::<Actor>().cloned())
            .require_authenticated()
            .map(|_| ())
    }

    async fn require_policy_admin(
        &self,
        actor: &Actor,
        organisation: &str,
    ) -> Result<(), tonic::Status> {
        require_policy_admin(&self.db, actor, organisation).await
    }

    async fn require_visibility_admin(
        &self,
        actor: &Actor,
        organisation: &str,
    ) -> Result<(), tonic::Status> {
        require_visibility_admin(&self.db, actor, organisation).await
    }

    async fn require_org_member(
        &self,
        actor: &Actor,
        organisation: &str,
    ) -> Result<(), tonic::Status> {
        require_org_access(&self.db, actor, organisation, OrgRole::Member)
            .await
            .map(|_| ())
    }

    fn require_subscription_name_access(
        &self,
        actor: &Actor,
        name: &str,
    ) -> Result<(), tonic::Status> {
        require_subscription_name_access(actor, name)
    }

    async fn require_notification_organisation(
        &self,
        actor: Option<&Actor>,
        requested: Option<String>,
    ) -> Result<Option<String>, tonic::Status> {
        notification_organisation(&self.db, actor, requested).await
    }

    async fn require_org_member_by_id(&self, actor: &Actor, id: Uuid) -> Result<(), tonic::Status> {
        require_org_access_by_id(&self.db, actor, id, OrgRole::Member)
            .await
            .map(|_| ())
    }

    async fn require_org_admin_by_id(&self, actor: &Actor, id: Uuid) -> Result<(), tonic::Status> {
        require_org_access_by_id(&self.db, actor, id, OrgRole::Admin)
            .await
            .map(|_| ())
    }

    async fn can_change_visibility(
        &self,
        actor: &Actor,
        organisation: &str,
    ) -> Result<bool, tonic::Status> {
        can_change_visibility(&self.db, actor, organisation).await
    }

    fn claims_user(&self, extensions: &http::Extensions) -> Result<Uuid, tonic::Status> {
        let claims = extensions
            .get::<crate::tokens::AppClaims>()
            .ok_or_else(|| tonic::Status::unauthenticated("missing auth context"))?;
        claims
            .user_id
            .parse()
            .map_err(|_| tonic::Status::internal("invalid user_id in token"))
    }

    fn has_user_session(&self, extensions: &http::Extensions) -> bool {
        extensions.get::<crate::tokens::AppClaims>().is_some()
    }

    async fn require_org_admin(
        &self,
        actor: &Actor,
        organisation: &str,
    ) -> Result<(), tonic::Status> {
        require_org_access(&self.db, actor, organisation, OrgRole::Admin)
            .await
            .map(|_| ())
    }

    async fn require_service_account(&self, actor: &Actor) -> Result<(), tonic::Status> {
        AuthenticatedActor(actor.clone())
            .require_service_account()
            .map(|_| ())
    }
}
