use anyhow::Context;

use crate::{grpc::GrpcClientState, state::State};

#[derive(clap::Parser)]
pub struct MetadataCommand {
    #[command(subcommand)]
    commands: Commands,
}

#[derive(clap::Subcommand)]
enum Commands {
    /// Move a stored metadata value into an organisation secret and replace it with secret://<org>/<secret> (org Admin). The value never leaves the server; rotate the credential afterwards, since the old value stays in the destination's history
    MoveToSecret(MoveToSecretCommand),
}

impl MetadataCommand {
    pub async fn execute(&self, state: &State) -> anyhow::Result<()> {
        match &self.commands {
            Commands::MoveToSecret(cmd) => cmd.execute(state).await,
        }
    }
}

#[derive(clap::Parser)]
pub struct MoveToSecretCommand {
    #[arg(long, short = 'o', visible_alias = "org")]
    organisation: String,

    /// The destination's name
    #[arg(long, visible_alias = "destination")]
    name: String,

    /// Metadata key whose value moves
    #[arg(long)]
    key: String,

    /// Secret to create with the value. Refused if it already exists, unless --overwrite
    #[arg(long)]
    secret: String,

    /// Replace an existing secret of that name with this value
    #[arg(long)]
    overwrite: bool,
}

impl MoveToSecretCommand {
    pub async fn execute(&self, state: &State) -> anyhow::Result<()> {
        let moved = state
            .grpc_client()
            .move_destination_metadata_to_secret(
                &self.organisation,
                &self.name,
                &self.key,
                &self.secret,
                self.overwrite,
            )
            .await
            .context("move destination metadata to secret")?;

        println!("{}", moved.reference);
        eprintln!(
            "{} @ {} now refers to {} (secret version {}). The old value is still in the \
             destination's history: rotate the credential and `forest secret set {} -o {}` with the new one.",
            self.name,
            self.key,
            moved.reference,
            moved.secret_version,
            self.secret,
            self.organisation
        );
        Ok(())
    }
}
