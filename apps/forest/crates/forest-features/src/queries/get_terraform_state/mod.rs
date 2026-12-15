use bytes::Bytes;
use forest_domain::protected_terraform_state::Version;
use forest_infrastructure::ports::{state_blobs::BlobError, state_envelope::EnvelopeError};
use forest_persistence::terraform_state::{ReadAttempt, StateAuthority, StateGate};

use crate::commands::write_terraform_state::{CODEC_BUDGET, Error, StateRequest};

pub mod http;

impl StateRequest<'_> {
    pub(super) async fn read(&self, auth: &dyn StateAuthority) -> Result<Option<Delivery>, Error> {
        let gate = &self.service.gate;
        let Some(read) = gate.authorize_release(&self.scope_id, auth).await? else {
            return Ok(None);
        };
        let mut delivery = Delivery {
            bytes: None,
            gate: gate.clone(),
            attempt: Some(read.attempt),
        };
        match self.open(read.version).await {
            Ok(bytes) => {
                delivery.bytes = Some(bytes);
                Ok(Some(delivery))
            }
            Err(error) => {
                delivery.finish(false).await;
                Err(error)
            }
        }
    }

    async fn open(&self, version: Version) -> Result<Bytes, Error> {
        let scope_id = &self.scope_id;
        let result = async {
            let sealed = self
                .service
                .blobs
                .get_verified(scope_id, &version.blob)
                .await?;
            Ok::<_, Error>(
                tokio::time::timeout(
                    CODEC_BUDGET,
                    self.service
                        .codec
                        .open(scope_id, version.id, &version.blob, &sealed),
                )
                .await
                .map_err(|_| EnvelopeError::Unavailable)??,
            )
        }
        .await;
        if matches!(
            result,
            Err(Error::Blob(BlobError::Integrity) | Error::Envelope(EnvelopeError::Integrity))
        ) {
            tracing::error!(scope_id, record = %version.id, "committed protected state failed integrity verification");
        }
        result
    }
}

pub(super) struct Delivery {
    pub(super) bytes: Option<Bytes>,
    gate: StateGate,
    attempt: Option<ReadAttempt>,
}

impl Delivery {
    pub(super) async fn finish(&mut self, completed: bool) {
        if let Some(attempt) = self.attempt.take() {
            response_audit(&self.gate, attempt, completed).await;
        }
    }
}

impl Drop for Delivery {
    fn drop(&mut self) {
        if let Some(attempt) = self.attempt.take() {
            let gate = self.gate.clone();
            tokio::spawn(async move { response_audit(&gate, attempt, false).await });
        }
    }
}

async fn response_audit(gate: &StateGate, attempt: ReadAttempt, completed: bool) {
    if gate.finish_read(attempt, completed).await.is_err() {
        tracing::warn!(completed, "protected state response outcome audit failed");
    }
}
