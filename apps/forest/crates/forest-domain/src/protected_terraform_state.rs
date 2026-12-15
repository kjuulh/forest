use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BlobRef {
    pub opaque_object_id: Uuid,
    pub version_id: String,
    pub ciphertext_sha256: [u8; 32],
    pub ciphertext_bytes: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Operation {
    Read,
    Write,
    Lock,
    Unlock,
    ForceUnlock,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Caller {
    pub actor: Uuid,
    pub credential: Uuid,
    pub grant: Option<Uuid>,
    pub assignment: Option<Uuid>,
    pub lease: Option<Uuid>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Lock {
    pub id: Uuid,
    pub owner: Uuid,
    pub generation: Uuid,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Revision {
    pub lineage: Uuid,
    pub serial: u64,
}

impl Revision {
    pub fn advances(self, previous: Self) -> bool {
        self.lineage == previous.lineage && self.serial > previous.serial
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Version {
    pub id: Uuid,
    pub revision: Revision,
    pub created_at: DateTime<Utc>,
    pub blob: BlobRef,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WriteFence {
    pub epoch: i64,
    pub writer_generation: Uuid,
    pub lock_generation: Uuid,
    pub expected_head: Option<Uuid>,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum MutationError {
    #[error("protected state writer is held")]
    Held,
    #[error("protected state lock does not match the caller")]
    WrongLock,
    #[error("protected state changed during publication")]
    Stale,
    #[error("state lineage or serial does not advance the current head")]
    Revision,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccessRecord {
    pub attempt_id: Uuid,
    pub actor: Uuid,
    pub version_id: Option<Uuid>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum StateFact {
    StateVersionPublished {
        version: Version,
    },
    LockAcquired {
        id: Uuid,
        generation: Uuid,
        actor: Uuid,
    },
    LockReleased {
        id: Uuid,
        generation: Uuid,
        actor: Uuid,
        forced: bool,
    },
    GrantUsed {
        grant: Uuid,
        actor: Uuid,
        operation: Operation,
    },
    AccessAttempted {
        access: AccessRecord,
    },
    PlaintextReleaseAuthorized {
        access: AccessRecord,
    },
    ResponseCompleted {
        access: AccessRecord,
    },
    ResponseAborted {
        access: AccessRecord,
    },
}

impl StateFact {
    pub const EVENT_TYPES: [&'static str; 8] = [
        "state_version_published",
        "lock_acquired",
        "lock_released",
        "grant_used",
        "access_attempted",
        "plaintext_release_authorized",
        "response_completed",
        "response_aborted",
    ];
}
