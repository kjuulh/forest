use std::{marker::PhantomData, sync::Arc};

use mire::{
    Aggregate, AggregateRoot, Command, HandledEvent, TransactionScope, TransactionalEventHandler,
};
use sqlx::PgConnection;

use crate::{CommandPipeline, PipelineError};

/// What a command decided, and the state it decided against.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome<A: Aggregate, E> {
    /// The events are saved and the inline projection has run on each of them. Carries the state
    /// after them, so a caller never has to read its own projection back.
    Recorded(A),
    /// The command had nothing to do, exactly like the stores' `!has_pending` no-op. No
    /// transaction was opened.
    Unchanged(A),
    /// The domain refused the command. No transaction was opened.
    Refused(E),
}

/// Handles a pure domain command against the aggregate the pipeline loaded, so a feature never has
/// to import mire to reach `Command::handle`.
pub fn handled<C>(
    command: C,
    root: &AggregateRoot<C::Aggregate>,
) -> Result<Vec<<C::Aggregate as Aggregate>::Event>, C::Error>
where
    C: Command,
{
    Ok(command.handle(&root.state)?.into_iter().collect())
}

impl CommandPipeline {
    /// A command with no read model to project. The `'static` bound is mire's: a
    /// `TransactionalEventHandler` is `'static`, and the no-op one is generic over the aggregate.
    pub async fn record<A, E>(
        &self,
        command: &'static str,
        name: &str,
        partition_key: Option<&str>,
        decide: impl FnOnce(&AggregateRoot<A>) -> Result<Vec<A::Event>, E>,
    ) -> Result<Outcome<A, E>, PipelineError>
    where
        A: Aggregate + 'static,
        A::Event: Clone,
    {
        self.record_in(
            command,
            name,
            partition_key,
            decide,
            NoProjection::<A>::default(),
        )
        .await
    }

    /// A command whose read model is written in the command's own transaction.
    ///
    /// `project` runs once per saved event, at that event's stream version, in the order the stores
    /// used before the pipeline existed: save, then project, then commit. A replay-safe
    /// `TransactionalEventHandler` can also register with a `ProjectionRunner`.
    ///
    /// `partition_key` names the tenant a mire 1.0 append would route on. mire 0.7 has no
    /// partitions, so it is accepted and ignored.
    pub async fn record_in<A, E>(
        &self,
        command: &'static str,
        name: &str,
        partition_key: Option<&str>,
        decide: impl FnOnce(&AggregateRoot<A>) -> Result<Vec<A::Event>, E>,
        project: impl TransactionalEventHandler<Aggregate = A>,
    ) -> Result<Outcome<A, E>, PipelineError>
    where
        A: Aggregate,
        A::Event: Clone,
    {
        self.record_in_with(command, name, partition_key, decide, || project)
            .await
    }

    /// Prepares an inline projection only after a non-empty decision, for transaction inputs
    /// that must not enter the event log.
    pub async fn record_in_with<A, E, P>(
        &self,
        _command: &'static str,
        name: &str,
        _partition_key: Option<&str>,
        decide: impl FnOnce(&AggregateRoot<A>) -> Result<Vec<A::Event>, E>,
        prepare: impl FnOnce() -> P,
    ) -> Result<Outcome<A, E>, PipelineError>
    where
        A: Aggregate,
        A::Event: Clone,
        P: TransactionalEventHandler<Aggregate = A>,
    {
        let root = self.store().load_or_default::<A>(name).await?;
        let events = match decide(&root) {
            Ok(events) if events.is_empty() => return Ok(Outcome::Unchanged(root.state)),
            Ok(events) => events,
            Err(refused) => return Ok(Outcome::Refused(refused)),
        };
        let state = self.commit_events(root, events, prepare()).await?;
        Ok(Outcome::Recorded(state))
    }

    /// Records events already decided on a root the caller loaded, without loading it again.
    ///
    /// `state` and `version` are the root the decision was made against; `version` is the
    /// optimistic expected version, so a concurrent write surfaces as `PipelineError::Store`'s
    /// concurrency conflict. An empty decision is the no-op `Outcome::Unchanged` and opens no
    /// transaction, and a refusal comes back as `Outcome::Refused`. Otherwise one transaction
    /// saves the events and runs the inline projection on each before committing.
    #[allow(clippy::too_many_arguments)]
    pub async fn record_loaded_in<A, E>(
        &self,
        command: &'static str,
        name: &str,
        partition_key: Option<&str>,
        state: A,
        version: i64,
        decided: Result<Vec<A::Event>, E>,
        project: impl TransactionalEventHandler<Aggregate = A>,
    ) -> Result<Outcome<A, E>, PipelineError>
    where
        A: Aggregate,
        A::Event: Clone,
    {
        let _ = (command, partition_key);

        let events = match decided {
            Ok(events) if events.is_empty() => return Ok(Outcome::Unchanged(state)),
            Ok(events) => events,
            Err(refused) => return Ok(Outcome::Refused(refused)),
        };
        let root = AggregateRoot::from_snapshot(
            format!("{}-{}", A::stream_category(), name),
            state,
            version,
        );
        let state = self.commit_events(root, events, project).await?;
        Ok(Outcome::Recorded(state))
    }

    async fn commit_events<A: Aggregate>(
        &self,
        root: AggregateRoot<A>,
        events: Vec<A::Event>,
        project: impl TransactionalEventHandler<Aggregate = A>,
    ) -> Result<A, PipelineError>
    where
        A::Event: Clone,
    {
        let mut batch = self.batch().await?;
        let state = batch.append(root, events, project).await?;
        batch.commit().await?;
        Ok(state)
    }

    pub async fn batch(&self) -> Result<CommandBatch<'_>, PipelineError> {
        Ok(CommandBatch {
            scope: self.store().begin_transaction().await?,
        })
    }
}

/// One atomic command spanning several streams and application rows in the same PostgreSQL database.
/// Like the underlying SQL transaction, it rolls back on drop unless explicitly committed.
pub struct CommandBatch<'a> {
    scope: TransactionScope<'a>,
}

impl CommandBatch<'_> {
    pub fn connection(&mut self) -> &mut PgConnection {
        self.scope.tx()
    }

    pub async fn record_in<A, E>(
        &mut self,
        _command: &'static str,
        name: &str,
        _partition_key: Option<&str>,
        decide: impl FnOnce(&AggregateRoot<A>) -> Result<Vec<A::Event>, E>,
        project: impl TransactionalEventHandler<Aggregate = A>,
    ) -> Result<Outcome<A, E>, PipelineError>
    where
        A: Aggregate,
        A::Event: Clone,
    {
        let root = self.scope.load_or_default::<A>(name).await?;
        let events = match decide(&root) {
            Ok(events) if events.is_empty() => return Ok(Outcome::Unchanged(root.state)),
            Ok(events) => events,
            Err(refused) => return Ok(Outcome::Refused(refused)),
        };
        let state = self.append(root, events, project).await?;
        Ok(Outcome::Recorded(state))
    }

    async fn append<A: Aggregate>(
        &mut self,
        mut root: AggregateRoot<A>,
        events: Vec<A::Event>,
        project: impl TransactionalEventHandler<Aggregate = A>,
    ) -> Result<A, PipelineError>
    where
        A::Event: Clone,
    {
        root.record_many(events.clone());
        self.scope.save(&mut root).await?;
        let mut recorded = self.scope.take_committed_events().into_iter();
        for event in events {
            let recorded = recorded
                .next()
                .expect("mire records every saved event with its position");
            project
                .handle(
                    HandledEvent {
                        event,
                        recorded: Arc::new(recorded),
                    },
                    self.scope.tx(),
                )
                .await
                .map_err(PipelineError::Project)?;
        }
        Ok(root.state)
    }

    pub async fn commit(self) -> Result<(), PipelineError> {
        self.scope.commit().await?;
        Ok(())
    }
}

/// A command with no read model to project.
struct NoProjection<A>(PhantomData<fn() -> A>);

impl<A> Default for NoProjection<A> {
    fn default() -> Self {
        Self(PhantomData)
    }
}

impl<A: Aggregate + 'static> TransactionalEventHandler for NoProjection<A> {
    type Aggregate = A;

    async fn handle(
        &self,
        _event: HandledEvent<A::Event>,
        _conn: &mut PgConnection,
    ) -> anyhow::Result<()> {
        Ok(())
    }
}
