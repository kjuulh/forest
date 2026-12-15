use deploy_components::DeployComponentCommand;
use get_component::GetComponentCommand;
use unpublish::UnpublishCommand;

use crate::state::State;

mod deploy_components;
mod get_component;
mod projection;
mod status;
mod unpublish;

#[derive(clap::Parser)]
#[command(subcommand_required = true, hide(true))]
pub struct AdminCommand {
    #[command(subcommand)]
    commands: Commands,
}

#[derive(clap::Subcommand)]
enum Commands {
    DeployComponent(DeployComponentCommand),
    GetComponent(GetComponentCommand),
    /// Read or change the release display projection settings.
    Projection(projection::ProjectionCommand),
    /// Remove a previously-published version. TASKS/025.
    Unpublish(UnpublishCommand),
    /// Show server version, commit, build time and round-trip latency.
    Status(status::StatusCommand),
}

impl Commands {
    pub async fn execute(&self, state: &State) -> anyhow::Result<()> {
        match self {
            Commands::DeployComponent(cmd) => cmd.execute(state).await,
            Commands::GetComponent(get_component_command) => {
                get_component_command.execute(state).await
            }
            Commands::Projection(cmd) => cmd.execute(state).await,
            Commands::Unpublish(cmd) => cmd.execute(state).await,
            Commands::Status(cmd) => cmd.execute(state).await,
        }
    }
}

impl AdminCommand {
    pub(super) fn sets_projection_settings(&self) -> bool {
        matches!(&self.commands, Commands::Projection(cmd) if cmd.is_set())
    }

    pub async fn execute(&self, state: &State) -> anyhow::Result<()> {
        self.commands.execute(state).await?;

        Ok(())
    }
}
