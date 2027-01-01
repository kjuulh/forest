use anyhow::Context;

use super::metadata_input::MetadataArgs;
use crate::{grpc::GrpcClientState, state::State};

#[derive(clap::Parser)]
pub struct UpdateCommand {
    #[arg(long, short = 'o')]
    organisation: String,

    #[arg(long)]
    name: String,

    #[command(flatten)]
    metadata: MetadataArgs,

    /// Treat the keys given (from `--metadata`, `--metadata-from-env` and
    /// `--metadata-stdin`) as the destination's entire metadata, deleting every
    /// key not named. Without this, keys you do not name are left alone.
    #[arg(long)]
    replace_metadata: bool,

    /// Replace the destination's sensitive-key set. Repeatable. Omit the flag
    /// entirely to leave the existing set alone; pass `--clear-sensitive` to
    /// empty it.
    #[arg(long = "sensitive", visible_alias = "sensitive-key")]
    sensitive: Vec<String>,

    /// Clear every destination-declared sensitive key. Keys the destination
    /// type declares sensitive stay hidden regardless.
    #[arg(long, conflicts_with = "sensitive")]
    clear_sensitive: bool,
}

impl UpdateCommand {
    pub async fn execute(&self, state: &State) -> anyhow::Result<()> {
        let metadata = self.metadata.resolve()?;

        let sensitive_keys = if self.clear_sensitive {
            Some(Vec::new())
        } else if self.sensitive.is_empty() {
            None
        } else {
            Some(self.sensitive.clone())
        };

        if self.replace_metadata && metadata.is_empty() {
            anyhow::bail!(
                "--replace-metadata with no metadata would delete every key; \
                 pass the keys to keep, or drop the flag"
            );
        }

        let warnings = state
            .grpc_client()
            .update_destination(
                &self.organisation,
                &self.name,
                metadata,
                sensitive_keys,
                !self.replace_metadata,
            )
            .await
            .context("update destination")?;
        for warning in &warnings {
            eprintln!("warning: {warning}");
        }

        Ok(())
    }
}
