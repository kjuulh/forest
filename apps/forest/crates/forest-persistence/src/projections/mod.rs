//! One `apply_*` per read model: the single definition of what an event means for the rows that
//! cache it.
//!
//! Replay-safe `TransactionalEventHandler`s guard writes by stream version and can register
//! with a `ProjectionRunner`. Legacy handlers without version guards, such as apps and triggers,
//! stay inline. Token creation also needs a hash that is deliberately absent from the event.

use anyhow::Context;
use mire::Aggregate;

/// `<category>-<organisation>/<name>` back to its two parts. Organisation and entity names both
/// exclude '/', so the id is injective and the first '/' separates them.
pub(crate) fn stream_parts<'a, A: Aggregate>(
    stream_id: &'a str,
    noun: &str,
) -> anyhow::Result<(&'a str, &'a str)> {
    let category = A::stream_category();
    let id = stream_id
        .strip_prefix(category)
        .and_then(|rest| rest.strip_prefix('-'))
        .with_context(|| format!("{stream_id} is not a {category} stream"))?;
    id.split_once('/')
        .with_context(|| format!("{stream_id} names no organisation and {noun}"))
}

/// The `TransactionalEventHandler` wrapper a projection needs: hands `apply` the event, the stream
/// id and the stream version.
macro_rules! projection_handler {
    ($rows:ty, $aggregate:ty, $event:ty) => {
        impl mire::TransactionalEventHandler for $rows {
            type Aggregate = $aggregate;

            async fn handle(
                &self,
                event: mire::HandledEvent<$event>,
                conn: &mut sqlx::PgConnection,
            ) -> anyhow::Result<()> {
                Self::apply(
                    &event.event,
                    event.stream_id(),
                    event.stream_version(),
                    conn,
                )
                .await
            }
        }
    };
}

pub mod approval_notifications;
pub mod apps;
pub mod components;
pub mod destinations;
pub mod event_sinks;
pub mod policies;
pub mod policy_scripts;
pub mod triggers;
