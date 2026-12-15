use std::sync::Arc;

use forest_domain::protected_terraform_state::{BlobRef, Lock};
use sqlx::PgPool;
use uuid::Uuid;

use super::{
    AuthorizedRead, ForceUnlockAuthority, Locator, PgStateGate, Post, ReadAttempt, Staging,
    StateAuthority, StateError,
};

pub type Fingerprint<'a> = dyn Fn(Uuid, Uuid) -> [u8; 32] + Sync + 'a;

#[async_trait::async_trait]
pub trait StateGatePort: Send + Sync {
    async fn resolve(&self, state_id: &str) -> Result<Option<Locator>, StateError>;
    async fn hold_after_restore(&self, scope_id: &str) -> Result<(), StateError>;
    async fn reserve(
        &self,
        scope_id: &str,
        auth: &dyn StateAuthority,
        post: Post,
        fingerprint: &Fingerprint<'_>,
    ) -> Result<Option<Staging>, StateError>;
    async fn can_stage(&self, stage: &Staging) -> Result<bool, StateError>;
    async fn commit_write(
        &self,
        auth: &dyn StateAuthority,
        stage: Staging,
        blob: BlobRef,
    ) -> Result<(), StateError>;
    async fn resolve_commit(
        &self,
        scope_id: &str,
        fingerprint: &[u8; 32],
    ) -> Result<(), StateError>;
    async fn lock(
        &self,
        scope_id: &str,
        auth: &dyn StateAuthority,
        id: Uuid,
    ) -> Result<Option<Lock>, StateError>;
    async fn unlock(
        &self,
        scope_id: &str,
        auth: &dyn StateAuthority,
        id: Uuid,
    ) -> Result<(), StateError>;
    async fn force_unlock(
        &self,
        scope_id: &str,
        auth: &dyn ForceUnlockAuthority,
        id: Uuid,
        generation: Uuid,
    ) -> Result<(), StateError>;
    async fn authorize_release(
        &self,
        scope_id: &str,
        auth: &dyn StateAuthority,
    ) -> Result<Option<AuthorizedRead>, StateError>;
    async fn finish_read(&self, attempt: ReadAttempt, completed: bool) -> Result<(), StateError>;
    async fn claim_abandoned(
        &self,
        scope_id: &str,
    ) -> Result<Vec<(Uuid, Option<String>)>, StateError>;
    async fn select_gc_version(
        &self,
        scope_id: &str,
        id: Uuid,
        version: &str,
    ) -> Result<Option<String>, StateError>;
    async fn finish_gc(&self, scope_id: &str, id: Uuid, version: &str) -> Result<(), StateError>;
}

/// The port owns each complete gate transaction, including fact staging and commit.
#[derive(Clone)]
pub struct StateGate(Arc<dyn StateGatePort>);

impl StateGate {
    pub fn new(pool: PgPool) -> Self {
        Self::with_port(PgStateGate { pool })
    }

    pub fn with_port(port: impl StateGatePort + 'static) -> Self {
        Self(Arc::new(port))
    }

    pub async fn resolve(&self, state_id: &str) -> Result<Option<Locator>, StateError> {
        self.0.resolve(state_id).await
    }

    /// Put a restored scope on hold before any writer, reader or collector starts.
    pub async fn hold_after_restore(&self, scope_id: &str) -> Result<(), StateError> {
        self.0.hold_after_restore(scope_id).await
    }

    pub async fn reserve(
        &self,
        scope_id: &str,
        auth: &dyn StateAuthority,
        post: Post,
        fingerprint: impl Fn(Uuid, Uuid) -> [u8; 32] + Send + Sync,
    ) -> Result<Option<Staging>, StateError> {
        self.0.reserve(scope_id, auth, post, &fingerprint).await
    }

    pub async fn can_stage(&self, stage: &Staging) -> Result<bool, StateError> {
        self.0.can_stage(stage).await
    }

    pub async fn commit_write(
        &self,
        auth: &dyn StateAuthority,
        stage: Staging,
        blob: BlobRef,
    ) -> Result<(), StateError> {
        self.0.commit_write(auth, stage, blob).await
    }

    pub async fn resolve_commit(
        &self,
        scope_id: &str,
        fingerprint: &[u8; 32],
    ) -> Result<(), StateError> {
        self.0.resolve_commit(scope_id, fingerprint).await
    }

    pub async fn lock(
        &self,
        scope_id: &str,
        auth: &dyn StateAuthority,
        id: Uuid,
    ) -> Result<Option<Lock>, StateError> {
        self.0.lock(scope_id, auth, id).await
    }

    pub async fn unlock(
        &self,
        scope_id: &str,
        auth: &dyn StateAuthority,
        id: Uuid,
    ) -> Result<(), StateError> {
        self.0.unlock(scope_id, auth, id).await
    }

    pub async fn force_unlock(
        &self,
        scope_id: &str,
        auth: &dyn ForceUnlockAuthority,
        id: Uuid,
        generation: Uuid,
    ) -> Result<(), StateError> {
        self.0.force_unlock(scope_id, auth, id, generation).await
    }

    pub async fn authorize_release(
        &self,
        scope_id: &str,
        auth: &dyn StateAuthority,
    ) -> Result<Option<AuthorizedRead>, StateError> {
        self.0.authorize_release(scope_id, auth).await
    }

    pub async fn finish_read(
        &self,
        attempt: ReadAttempt,
        completed: bool,
    ) -> Result<(), StateError> {
        self.0.finish_read(attempt, completed).await
    }

    pub async fn claim_abandoned(
        &self,
        scope_id: &str,
    ) -> Result<Vec<(Uuid, Option<String>)>, StateError> {
        self.0.claim_abandoned(scope_id).await
    }

    pub async fn select_gc_version(
        &self,
        scope_id: &str,
        id: Uuid,
        version: &str,
    ) -> Result<Option<String>, StateError> {
        self.0.select_gc_version(scope_id, id, version).await
    }

    pub async fn finish_gc(
        &self,
        scope_id: &str,
        id: Uuid,
        version: &str,
    ) -> Result<(), StateError> {
        self.0.finish_gc(scope_id, id, version).await
    }
}
