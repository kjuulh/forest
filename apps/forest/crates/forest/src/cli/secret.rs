use std::io::{IsTerminal, Read};
use std::path::PathBuf;

use anyhow::Context;
use forest_grpc_interface::OrgSecret;
use serde::Serialize;
use tabled::Tabled;

use crate::{
    cli::{
        output::{self, OutputFormat},
        prompts,
    },
    grpc::GrpcClientState,
    state::State,
};

#[derive(clap::Parser)]
pub struct SecretCommand {
    #[command(subcommand)]
    commands: Commands,
}

#[derive(clap::Subcommand)]
enum Commands {
    /// Create or replace an organisation secret (org Admin). The value comes from stdin or --from-file, never an argument
    Set(SetCommand),
    /// List the organisation's secrets: names, versions and who changed them, never values
    List(ListCommand),
    /// Delete an organisation secret (org Admin). Destinations that refer to it fail their next release
    Delete(DeleteCommand),
}

impl SecretCommand {
    pub fn is_mutation(&self) -> bool {
        matches!(self.commands, Commands::Set(_) | Commands::Delete(_))
    }

    pub async fn execute(&self, state: &State) -> anyhow::Result<()> {
        match &self.commands {
            Commands::Set(cmd) => cmd.execute(state).await,
            Commands::List(cmd) => cmd.execute(state).await,
            Commands::Delete(cmd) => cmd.execute(state).await,
        }
    }
}

async fn organisation(state: &State, flag: &Option<String>) -> anyhow::Result<String> {
    match flag {
        Some(o) => Ok(o.clone()),
        None => prompts::select_organisation(state).await,
    }
}

#[derive(clap::Parser)]
pub struct SetCommand {
    /// Secret name: 1-128 characters of A-Z, a-z, 0-9, '-', '_' and '.'
    name: String,

    #[arg(long, short = 'o', visible_alias = "org")]
    organisation: Option<String>,

    /// Read the value from this file instead of stdin
    #[arg(long, value_name = "PATH")]
    from_file: Option<PathBuf>,
}

impl SetCommand {
    pub async fn execute(&self, state: &State) -> anyhow::Result<()> {
        let value = match &self.from_file {
            Some(path) => std::fs::read_to_string(path)
                .with_context(|| format!("read the secret value from {}", path.display()))?,
            None => {
                let stdin = std::io::stdin();
                if stdin.is_terminal() {
                    anyhow::bail!(
                        "pipe the value on stdin or pass --from-file; forest never takes a secret \
                         value as an argument. Example: `printf '%s' \"$TOKEN\" | forest secret set {}`",
                        self.name
                    );
                }
                let mut value = String::new();
                stdin
                    .lock()
                    .read_to_string(&mut value)
                    .context("read the secret value from stdin")?;
                value
            }
        };
        let value = without_trailing_newline(value);
        if value.is_empty() {
            anyhow::bail!("the secret value is empty");
        }

        let organisation = organisation(state, &self.organisation).await?;
        let secret = state
            .grpc_client()
            .set_secret(&organisation, &self.name, &value)
            .await
            .context("set secret")?;

        eprintln!(
            "set {} (version {}); refer to it as secret://{}/{}",
            secret.name, secret.version, secret.organisation, secret.name
        );
        Ok(())
    }
}

fn without_trailing_newline(mut value: String) -> String {
    if value.ends_with('\n') {
        value.pop();
        if value.ends_with('\r') {
            value.pop();
        }
    }
    value
}

#[derive(clap::Parser)]
pub struct ListCommand {
    #[arg(long, short = 'o', visible_alias = "org")]
    organisation: Option<String>,
}

#[derive(Debug, Serialize, Tabled)]
struct SecretRow {
    #[tabled(rename = "Name")]
    name: String,
    #[tabled(rename = "Version")]
    version: i64,
    #[tabled(rename = "Updated")]
    updated_at: String,
    #[tabled(rename = "Updated by")]
    updated_by: String,
    #[tabled(rename = "Reference")]
    reference: String,
}

impl From<OrgSecret> for SecretRow {
    fn from(s: OrgSecret) -> Self {
        Self {
            reference: format!("secret://{}/{}", s.organisation, s.name),
            name: s.name,
            version: s.version,
            updated_at: s.updated_at,
            updated_by: s.updated_by,
        }
    }
}

impl ListCommand {
    pub async fn execute(&self, state: &State) -> anyhow::Result<()> {
        let organisation = organisation(state, &self.organisation).await?;
        let secrets = state
            .grpc_client()
            .list_secrets(&organisation)
            .await
            .context("list secrets")?;
        let rows: Vec<SecretRow> = secrets.into_iter().map(SecretRow::from).collect();

        let format = &state.config.format;
        if rows.is_empty() {
            match format {
                OutputFormat::Json => println!("[]"),
                OutputFormat::Pretty => eprintln!("No secrets in {organisation}"),
                _ => {}
            }
            return Ok(());
        }
        print!("{}", output::render(format, &rows));
        Ok(())
    }
}

#[derive(clap::Parser)]
pub struct DeleteCommand {
    name: String,

    #[arg(long, short = 'o', visible_alias = "org")]
    organisation: Option<String>,
}

impl DeleteCommand {
    pub async fn execute(&self, state: &State) -> anyhow::Result<()> {
        let organisation = organisation(state, &self.organisation).await?;
        state
            .grpc_client()
            .delete_secret(&organisation, &self.name)
            .await
            .context("delete secret")?;
        eprintln!("deleted {}", self.name);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_trailing_newline_is_dropped() {
        assert_eq!(without_trailing_newline("abc\n".into()), "abc");
        assert_eq!(without_trailing_newline("abc\r\n".into()), "abc");
        assert_eq!(without_trailing_newline("abc\n\n".into()), "abc\n");
        assert_eq!(without_trailing_newline("abc".into()), "abc");
    }

    fn secret() -> OrgSecret {
        OrgSecret {
            organisation: "acme".into(),
            name: "runs-token".into(),
            version: 3,
            created_at: "2026-12-01T00:00:00Z".into(),
            updated_at: "2026-12-02T00:00:00Z".into(),
            updated_by: "kasper".into(),
        }
    }

    #[test]
    fn json_lists_metadata_and_the_reference() {
        let rows = vec![SecretRow::from(secret())];
        let json: serde_json::Value =
            serde_json::from_str(&output::render(&OutputFormat::Json, &rows)).unwrap();
        assert_eq!(json[0]["name"], "runs-token");
        assert_eq!(json[0]["version"], 3);
        assert_eq!(json[0]["reference"], "secret://acme/runs-token");
    }

    #[test]
    fn name_format_is_just_the_names() {
        let rows = vec![SecretRow::from(secret())];
        assert_eq!(output::render(&OutputFormat::Name, &rows), "runs-token\n");
    }
}
