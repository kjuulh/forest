use std::{collections::HashMap, sync::Arc, time::Duration};

use axum::http::HeaderMap;
use forest_domain::protected_terraform_state::{BlobRef, Lock, MutationError, Operation, Revision};
use forest_infrastructure::ports::{
    state_blobs::{BlobError, StateBlobs},
    state_envelope::{EnvelopeError, StateEnvelope},
};
use forest_persistence::terraform_state::{
    Locator, Post, Staging, StateAuthority, StateError, StateGate,
};
use hmac::{Hmac, Mac};
use sha2::Sha256;
use uuid::Uuid;
use zeroize::Zeroizing;

mod cron;
pub mod http;
pub use cron::StateGc;

pub(crate) const CODEC_BUDGET: Duration = Duration::from_secs(8);

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    State(#[from] StateError),
    #[error(transparent)]
    Blob(#[from] BlobError),
    #[error(transparent)]
    Envelope(#[from] EnvelopeError),
}

pub trait StateAuthorizer: Send + Sync {
    /// A legacy backend token is not protected state authority. The implementation binds a
    /// validated credential and its live grant or assignment to this scope and operation.
    fn admit(
        &self,
        headers: &HeaderMap,
        scope_id: &str,
        operation: Operation,
    ) -> Result<Box<dyn StateAuthority>, StateError>;
}

#[derive(Clone, Copy)]
pub enum StateClass {
    Prod,
    Nonprod,
}

impl StateClass {
    fn as_str(self) -> &'static str {
        match self {
            Self::Prod => "prod",
            Self::Nonprod => "nonprod",
        }
    }
}

pub struct AttestedScope {
    pub organisation_id: Uuid,
    pub environment_id: Uuid,
    pub project_id: Uuid,
    pub binding_id: Uuid,
    pub writer_generation: Uuid,
}

impl AttestedScope {
    fn matches(&self, row: &Locator) -> bool {
        self.organisation_id == row.organisation_id
            && self.environment_id == row.environment_id
            && self.project_id == row.project_id
            && self.binding_id == row.binding_id
    }
}

#[derive(Clone)]
pub struct ProtectedState {
    pub(crate) gate: StateGate,
    pub(crate) blobs: StateBlobs,
    class: StateClass,
    scopes: Arc<HashMap<String, AttestedScope>>,
    authorizer: Arc<dyn StateAuthorizer>,
    pub(crate) codec: StateEnvelope,
    receipt_key: Arc<Zeroizing<[u8; 32]>>,
}

pub struct Providers {
    pub blobs: StateBlobs,
    pub class: StateClass,
    pub scopes: HashMap<String, AttestedScope>,
    pub authorizer: Arc<dyn StateAuthorizer>,
    pub codec: StateEnvelope,
    pub receipt_key: Zeroizing<[u8; 32]>,
}

impl ProtectedState {
    pub fn new(gate: StateGate, providers: Providers) -> Self {
        Self {
            gate,
            blobs: providers.blobs,
            class: providers.class,
            scopes: Arc::new(providers.scopes),
            authorizer: providers.authorizer,
            codec: providers.codec,
            receipt_key: Arc::new(providers.receipt_key),
        }
    }

    pub fn collector(&self, collector: StateBlobs) -> StateGc {
        StateGc::new(
            self.gate.clone(),
            collector,
            self.scopes.keys().cloned().collect(),
        )
    }

    pub async fn resolve(&self, state_id: &str) -> Result<Option<StateRequest<'_>>, Error> {
        let Some(row) = self.gate.resolve(state_id).await? else {
            return Ok(None);
        };
        let keys = self
            .scopes
            .get(&row.scope_id)
            .filter(|scope| scope.matches(&row) && row.class == self.class.as_str())
            .ok_or(StateError::Unauthorized)?;
        Ok(Some(StateRequest {
            service: self,
            scope_id: row.scope_id,
            active: row.active,
            generation: keys.writer_generation,
        }))
    }

    async fn stage(&self, stage: &Staging, body: &[u8]) -> Result<BlobRef, Error> {
        if !self.gate.can_stage(stage).await? {
            return Err(StateError::Conflict.into());
        }
        let sealed = tokio::time::timeout(
            CODEC_BUDGET,
            self.codec.seal(&stage.scope_id, stage.id, body),
        )
        .await
        .map_err(|_| EnvelopeError::Unavailable)??;
        if !self.gate.can_stage(stage).await? {
            return Err(StateError::Conflict.into());
        }
        Ok(self.blobs.stage(&stage.scope_id, stage.id, sealed).await?)
    }
}

pub struct StateRequest<'a> {
    pub(crate) service: &'a ProtectedState,
    pub(crate) scope_id: String,
    generation: Uuid,
    active: bool,
}

impl StateRequest<'_> {
    pub(crate) fn admit(
        &self,
        headers: &HeaderMap,
        operation: Operation,
    ) -> Result<Box<dyn StateAuthority>, Error> {
        let authority = self
            .service
            .authorizer
            .admit(headers, &self.scope_id, operation)?;
        if !self.active {
            return Err(StateError::Refused(MutationError::Held).into());
        }
        Ok(authority)
    }

    async fn publish(
        &self,
        auth: &dyn StateAuthority,
        lock_id: Uuid,
        revision: Revision,
        body: &[u8],
    ) -> Result<(), Error> {
        let service = self.service;
        let scope_id = &self.scope_id;
        let key = service.receipt_key.as_ref().as_ref();
        let tag = keyed_tag(key, b"forest/terraform-state-body/v1\0", &[body]);
        let post = Post {
            lock_id,
            writer_generation: self.generation,
            revision,
        };
        let Some(stage) = service
            .gate
            .reserve(scope_id, auth, post, |credential, lock_generation| {
                keyed_tag(
                    key,
                    b"forest/terraform-state-receipt/v1\0",
                    &[
                        scope_id.as_bytes(),
                        credential.as_bytes(),
                        lock_generation.as_bytes(),
                        &tag,
                    ],
                )
            })
            .await?
        else {
            return Ok(());
        };
        let blob = service.stage(&stage, body).await?;
        Ok(service.gate.commit_write(auth, stage, blob).await?)
    }

    async fn acquire(&self, auth: &dyn StateAuthority, id: Uuid) -> Result<Option<Lock>, Error> {
        Ok(self.service.gate.lock(&self.scope_id, auth, id).await?)
    }

    async fn release(&self, auth: &dyn StateAuthority, id: Uuid) -> Result<(), Error> {
        Ok(self.service.gate.unlock(&self.scope_id, auth, id).await?)
    }
}

fn keyed_tag(key: &[u8], label: &[u8], fields: &[&[u8]]) -> [u8; 32] {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC accepts any key length");
    mac.update(label);
    for field in fields {
        mac.update(field);
    }
    mac.finalize().into_bytes().into()
}
