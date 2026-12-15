use std::sync::Arc;

use async_trait::async_trait;
use mire::{
    Event, EventData, EventStore, EventStoreError, ExpectedVersion, ReadDirection, StreamQuery,
};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use uuid::Uuid;

/// The metadata key the mire 0.7 adapter records an event's id under, so a retry can recognise
/// its own earlier write. It is a marker for that lookup, not a mire receipt.
pub const EVENT_ID: &str = "event_id";

/// Where a fact goes. mire 0.8 appends within `partition`; mire 0.7 has no partitions and
/// ignores it.
#[derive(Debug, Clone, Copy)]
pub struct StreamAddress<'a> {
    pub partition: &'a str,
    pub stream: &'a str,
    pub category: &'a str,
}

/// One fact. `id` is deterministic for the fact and doubles as its mire request id: a 0.8
/// adapter sends each event as its own append request under `RequestId(id)`, so a replay
/// dedupes per fact even when the relay batches facts differently between attempts.
pub struct AppendEvent<'a> {
    pub id: Uuid,
    pub event_type: &'static str,
    pub payload: &'a serde_json::Value,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppendOutcome {
    /// The batch is on the stream: `appended` events now, the rest by an earlier attempt.
    Recorded { appended: usize },
    /// The stream moved past the version appended at. The first `recorded` events of the batch
    /// are on it, confirmed by reading after the failed append; the rest are not.
    Conflict { recorded: usize },
}

#[derive(Debug, thiserror::Error)]
#[error("mire append failed")]
pub struct MireAppendError(#[source] pub Box<dyn std::error::Error + Send + Sync>);

#[async_trait]
pub trait MireAppendPort: Send + Sync {
    /// Appends `events` in order directly after version `at` (0 for a new stream). An earlier
    /// attempt at the same `at` that recorded the batch, or a leading part of it, is recognised
    /// by id at its positions after `at` and is not recorded twice.
    async fn append(
        &self,
        address: StreamAddress<'_>,
        at: i64,
        events: &[AppendEvent<'_>],
    ) -> Result<AppendOutcome, MireAppendError>;

    /// The stream's current version; 0 for a stream that does not exist.
    async fn version(&self, address: StreamAddress<'_>) -> Result<i64, MireAppendError>;
}

#[derive(Clone)]
pub struct MireAppend(Arc<dyn MireAppendPort>);

impl MireAppend {
    pub fn new(port: impl MireAppendPort + 'static) -> Self {
        Self(Arc::new(port))
    }

    pub fn event_store(events: EventStore) -> Self {
        Self::new(EventStoreAppend(events))
    }

    pub async fn append(
        &self,
        address: StreamAddress<'_>,
        at: i64,
        events: &[AppendEvent<'_>],
    ) -> Result<AppendOutcome, MireAppendError> {
        self.0.append(address, at, events).await
    }

    pub async fn version(&self, address: StreamAddress<'_>) -> Result<i64, MireAppendError> {
        self.0.version(address).await
    }
}

/// mire 0.7 has no append ids. Each write is a compare-and-set at an exact version, so an
/// earlier attempt can only have written the range directly after it; after a failed write the
/// adapter reads exactly that range to tell its own earlier write from someone else's.
struct EventStoreAppend(EventStore);

struct Raw {
    event_type: &'static str,
    payload: serde_json::Value,
}

impl Serialize for Raw {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.payload.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for Raw {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(Self {
            event_type: "",
            payload: serde_json::Value::deserialize(deserializer)?,
        })
    }
}

impl EventData for Raw {
    fn event_type(&self) -> &'static str {
        self.event_type
    }
}

fn failed(error: EventStoreError) -> MireAppendError {
    MireAppendError(Box::new(error))
}

fn expected(at: i64) -> ExpectedVersion {
    if at == 0 {
        ExpectedVersion::NoStream
    } else {
        ExpectedVersion::Exact(at)
    }
}

impl EventStoreAppend {
    /// How many leading events of `events` sit at versions `at + 1`, `at + 2`, … Reads at most
    /// `events.len()` events, whatever the stream's length.
    async fn confirmed(
        &self,
        stream: &str,
        at: i64,
        events: &[AppendEvent<'_>],
    ) -> Result<usize, MireAppendError> {
        let query = StreamQuery {
            direction: ReadDirection::Forward,
            from_version: at + 1,
            limit: events.len() as i64,
        };
        let recorded = match self.0.read_stream(stream, query).await {
            Ok(recorded) => recorded,
            Err(EventStoreError::StreamNotFound(_)) => Vec::new(),
            Err(error) => return Err(failed(error)),
        };
        Ok(events
            .iter()
            .zip(&recorded)
            .enumerate()
            .take_while(|(position, (event, record))| {
                record.stream_version == at + 1 + *position as i64
                    && record.metadata[EVENT_ID].as_str() == Some(&event.id.to_string())
            })
            .count())
    }

    /// Whether the compare-and-set at `at` wrote `events`.
    async fn write(
        &self,
        address: StreamAddress<'_>,
        at: i64,
        events: &[AppendEvent<'_>],
    ) -> Result<bool, MireAppendError> {
        let batch: Vec<Event<Raw>> = events
            .iter()
            .map(|event| Event {
                event: Raw {
                    event_type: event.event_type,
                    payload: event.payload.clone(),
                },
                metadata: serde_json::json!({ EVENT_ID: event.id }),
            })
            .collect();
        match self
            .0
            .append(address.stream, address.category, expected(at), &batch)
            .await
        {
            Ok(_) => Ok(true),
            Err(EventStoreError::ConcurrencyConflict { .. }) => Ok(false),
            Err(error) => Err(failed(error)),
        }
    }
}

#[async_trait]
impl MireAppendPort for EventStoreAppend {
    async fn append(
        &self,
        address: StreamAddress<'_>,
        at: i64,
        events: &[AppendEvent<'_>],
    ) -> Result<AppendOutcome, MireAppendError> {
        let mut done = 0;
        while done < events.len() {
            if self
                .write(address, at + done as i64, &events[done..])
                .await?
            {
                return Ok(AppendOutcome::Recorded {
                    appended: events.len() - done,
                });
            }
            let confirmed = self.confirmed(address.stream, at, events).await?;
            if confirmed <= done {
                return Ok(AppendOutcome::Conflict { recorded: done });
            }
            done = confirmed;
        }
        Ok(AppendOutcome::Recorded { appended: 0 })
    }

    async fn version(&self, address: StreamAddress<'_>) -> Result<i64, MireAppendError> {
        let query = StreamQuery {
            direction: ReadDirection::Backward,
            from_version: 0,
            limit: 1,
        };
        match self.0.read_stream(address.stream, query).await {
            Ok(events) => Ok(events.first().map_or(0, |event| event.stream_version)),
            Err(EventStoreError::StreamNotFound(_)) => Ok(0),
            Err(error) => Err(failed(error)),
        }
    }
}

#[cfg(test)]
#[path = "mire_append_tests.rs"]
mod tests;
