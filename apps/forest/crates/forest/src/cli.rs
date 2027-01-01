use clap::Parser;

use crate::state::{Config, State};

mod add;
mod admin;
mod auth;
mod bootstrap;
mod components;
mod context;
mod destination;
mod docs;
mod environment;
mod global;
mod init;
mod notifications;
mod organisation;
mod policy;
mod project;
mod release;
mod run;
mod run_output;
mod run_script;
mod secret;
mod self_cmd;
mod shell;
mod state;
mod stdin_value;
mod template;
mod tmp;
mod tool;
mod update;
mod validate;

pub(crate) mod output;
pub(crate) mod prompts;

mod commands;
mod context_env;
mod handler;

#[derive(Parser)]
#[command(
    author,
    version,
    long_version = self_cmd::long_version(),
    about,
    long_about,
    subcommand_required = true,
    after_help = "Run 'forest docs' for comprehensive documentation, component authoring guides, and configuration reference."
)]
pub struct Command {
    #[command(subcommand)]
    command: Option<commands::Commands>,

    #[command(flatten)]
    config: Config,
}

impl Command {
    pub fn verbose(&self) -> u8 {
        self.config.verbose
    }
}

/// Parses the command line, recording the command path and flag names on
/// the invocation span. On `--help`, `--version` or a usage error clap's
/// output is printed and the exit code returned.
pub fn parse(tel: &nospan::Telemetry) -> Result<Command, std::process::ExitCode> {
    tel.parse::<Command>()
}

pub async fn execute(cli: Command) -> anyhow::Result<()> {
    context_env::apply_context_env_overlay(&cli);
    context_env::maybe_print_context_banner(&cli);

    let state = State::new(cli.config.clone()).await?;

    notmad::Mad::builder()
        .add(state.drop_queue.clone())
        .add(handler::CommandHandler::new(cli, &state))
        .run()
        .await
        .map_err(handler::unwrap_run_errors)?;

    Ok(())
}

#[cfg(test)]
mod tests;
