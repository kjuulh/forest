//! Runs the parsed command as a notmad component next to the drop queue.

use notmad::{Component, ComponentInfo, MadError};
use tokio_util::sync::CancellationToken;

use super::{Command, commands::Commands, self_cmd};
use crate::state::State;

pub(super) fn unwrap_run_errors(error: MadError) -> anyhow::Error {
    match error {
        MadError::Inner(error) => error,
        MadError::RunError { run } => run,
        MadError::CloseError { close } => close,
        MadError::AggregateError(aggregate_error) => {
            let errors = aggregate_error
                .take_errors()
                .into_iter()
                .map(unwrap_run_errors)
                .collect::<Vec<_>>();

            let mut combined = Vec::new();

            for error in errors {
                combined.push(format!("{:?}", error));
            }

            anyhow::anyhow!(
                "{}",
                combined
                    .into_iter()
                    .filter(|i| !i.trim().is_empty())
                    .collect::<Vec<_>>()
                    .join("\n\n")
            )
        }
        _ => todo!("error is not implemented, and not intended"),
    }
}

pub(super) struct CommandHandler {
    state: State,
    cli: Command,
}

impl CommandHandler {
    pub(super) fn new(cli: Command, state: &State) -> Self {
        Self {
            state: state.clone(),
            cli,
        }
    }

    async fn handle(&self) -> anyhow::Result<()> {
        let state = &self.state;
        let cli = &self.cli;

        let command = cli
            .command
            .as_ref()
            .expect("commands are required should've been caught by clap");

        let print_nag = match command {
            Commands::Self_(_) => false,
            Commands::Global(cmd) => !cmd.is_silent(),
            Commands::Policy(cmd) => !cmd.is_local(),
            _ => true,
        };

        let result = match command {
            Commands::Init(cmd) => cmd.execute(state).await,
            Commands::Add(cmd) => cmd.execute(state).await,
            Commands::Generate(cmd) => cmd.execute(state).await,
            Commands::Publish(cmd) => cmd.execute(state).await,
            Commands::Validate(cmd) => cmd.execute(state).await,
            Commands::Update(cmd) => cmd.execute(state).await,
            Commands::Run(cmd) => cmd.execute(state).await,
            Commands::Release(cmd) => cmd.execute(state).await,
            Commands::Project(cmd) => cmd.execute(state).await,
            Commands::Destination(cmd) => cmd.execute(state).await,
            Commands::Secret(cmd) => cmd.execute(state).await,
            Commands::Policy(cmd) => cmd.execute(state).await,
            Commands::State(cmd) => cmd.execute(state).await,
            Commands::Environment(cmd) => cmd.execute(state).await,
            Commands::Organisation(cmd) => cmd.execute(state).await,
            Commands::Notifications(cmd) => cmd.execute(state).await,
            Commands::Components(cmd) => cmd.execute(state).await,
            Commands::Docs(cmd) => cmd.execute(state).await,
            Commands::Admin(cmd) => cmd.execute(state).await,
            Commands::Auth(cmd) => cmd.execute(state).await,
            Commands::Context(cmd) => cmd.execute(state).await,
            Commands::Tool(cmd) => cmd.execute(state).await,
            Commands::Template(cmd) => cmd.execute(state).await,
            Commands::Global(cmd) => cmd.execute(state).await,
            Commands::Shell(cmd) => cmd.execute(state).await,
            Commands::Tmp(cmd) => cmd.execute(state).await,
            Commands::Bootstrap(cmd) => cmd.execute(state).await,
            Commands::Self_(cmd) => cmd.execute(state).await,
        };

        if print_nag && result.is_ok() {
            self_cmd::maybe_print_update_nag().await;
        }

        result
    }
}

impl Component for CommandHandler {
    fn info(&self) -> ComponentInfo {
        "forest/command".into()
    }

    async fn run(&self, cancellation_token: CancellationToken) -> Result<(), MadError> {
        tokio::select! {
            _ = cancellation_token.cancelled() => {},
            res = self.handle() => {
                res?;
            }
        }

        Ok(())
    }
}
