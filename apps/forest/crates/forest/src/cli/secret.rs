use std::io::{IsTerminal, Read};
use std::path::PathBuf;

use anyhow::Context;
use forest_grpc_interface::{OrgSecret, SecretVersion};
use serde::Serialize;
use tabled::Tabled;

use crate::{
    cli::{
        output::{self, OutputFormat},
        prompts,
    },
    grpc::{GrpcClientState, SecretSettingsRequest},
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
    /// List the organisation's secrets: names, versions, rotation, use policy and the destinations that use them, never values
    List(ListCommand),
    /// Show one secret's metadata, use policy and the destinations that use it, never its value
    Show(ShowCommand),
    /// Change a secret's description or rotation interval without touching its value (org Admin)
    Update(UpdateCommand),
    /// Show or set who may use a secret (org Admin to set)
    Policy(PolicyCommand),
    /// List a secret's versions: who set each and whether it is disabled, never values
    Versions(VersionsCommand),
    /// Disable a version for good, the emergency revoke (org Admin). Disabling the latest makes every use fail until a new value is set
    DisableVersion(DisableVersionCommand),
    /// Delete an organisation secret (org Admin). Destinations that refer to it fail their next release
    Delete(DeleteCommand),
}

impl SecretCommand {
    pub fn is_mutation(&self) -> bool {
        match &self.commands {
            Commands::Set(_)
            | Commands::Update(_)
            | Commands::DisableVersion(_)
            | Commands::Delete(_) => true,
            Commands::Policy(cmd) => cmd.changes_policy(),
            Commands::List(_) | Commands::Show(_) | Commands::Versions(_) => false,
        }
    }

    pub async fn execute(&self, state: &State) -> anyhow::Result<()> {
        match &self.commands {
            Commands::Set(cmd) => cmd.execute(state).await,
            Commands::List(cmd) => cmd.execute(state).await,
            Commands::Show(cmd) => cmd.execute(state).await,
            Commands::Update(cmd) => cmd.execute(state).await,
            Commands::Policy(cmd) => cmd.execute(state).await,
            Commands::Versions(cmd) => cmd.execute(state).await,
            Commands::DisableVersion(cmd) => cmd.execute(state).await,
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

#[derive(clap::Args, Default)]
struct SettingsArgs {
    /// What the secret is for, shown to members. An empty string clears it
    #[arg(long)]
    description: Option<String>,

    /// Flag the secret as due for rotation this many days after its value was last set. 0 clears it
    #[arg(long, value_name = "DAYS")]
    rotate_after_days: Option<u32>,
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

    #[command(flatten)]
    settings: SettingsArgs,

    /// Allow only these uses, set together with the value (repeatable): destination:<name>, environment:<name>, project:<name> or integration:<id>, '*' matching any characters
    #[arg(long = "allow", value_name = "SELECTOR")]
    allow: Vec<String>,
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
            .set_secret(
                &organisation,
                &self.name,
                &value,
                SecretSettingsRequest {
                    description: self.settings.description.clone(),
                    rotate_after_days: self.settings.rotate_after_days,
                    use_policy: (!self.allow.is_empty()).then(|| self.allow.clone()),
                },
            )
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
    #[tabled(rename = "Description")]
    description: String,
    #[tabled(rename = "Rotation", display = "display_rotation")]
    #[serde(flatten)]
    rotation: Rotation,
    #[tabled(rename = "Latest disabled")]
    latest_version_disabled: bool,
    #[tabled(rename = "Use policy", display = "display_policy")]
    use_policy: Vec<String>,
    #[tabled(rename = "Used by", display = "display_used_by")]
    used_by: Vec<Usage>,
    #[tabled(rename = "Reference")]
    reference: String,
}

#[derive(Debug, Serialize)]
struct Rotation {
    rotate_after_days: Option<u32>,
    rotation_due: bool,
}

#[derive(Debug, Serialize)]
struct Usage {
    kind: String,
    name: String,
    key: String,
}

fn display_rotation(r: &Rotation) -> String {
    match (r.rotate_after_days, r.rotation_due) {
        (None, _) => "-".into(),
        (Some(days), true) => format!("due (every {days}d)"),
        (Some(days), false) => format!("every {days}d"),
    }
}

fn display_policy(policy: &[String]) -> String {
    if policy.is_empty() {
        "any use in the organisation".into()
    } else {
        policy.join(", ")
    }
}

fn display_used_by(used_by: &[Usage]) -> String {
    if used_by.is_empty() {
        "-".into()
    } else {
        used_by
            .iter()
            .map(|u| format!("{}:{} ({})", u.kind, u.name, u.key))
            .collect::<Vec<_>>()
            .join(", ")
    }
}

impl From<OrgSecret> for SecretRow {
    fn from(s: OrgSecret) -> Self {
        Self {
            reference: format!("secret://{}/{}", s.organisation, s.name),
            name: s.name,
            version: s.version,
            updated_at: s.updated_at,
            updated_by: s.updated_by,
            description: s.description,
            rotation: Rotation {
                rotate_after_days: (s.rotate_after_days > 0).then_some(s.rotate_after_days),
                rotation_due: s.rotation_due,
            },
            latest_version_disabled: s.latest_version_disabled,
            use_policy: s.use_policy,
            used_by: s
                .used_by
                .into_iter()
                .map(|u| Usage {
                    kind: u.kind,
                    name: u.name,
                    key: u.key,
                })
                .collect(),
        }
    }
}

fn print_secrets(state: &State, organisation: &str, secrets: Vec<OrgSecret>) {
    let rows: Vec<SecretRow> = secrets.into_iter().map(SecretRow::from).collect();
    let format = &state.config.format;
    if rows.is_empty() {
        match format {
            OutputFormat::Json => println!("[]"),
            OutputFormat::Pretty => eprintln!("No secrets in {organisation}"),
            _ => {}
        }
        return;
    }
    print!("{}", output::render(format, &rows));
    if matches!(format, OutputFormat::Pretty) {
        eprintln!(
            "Used by lists destinations only; Forage shows the event-sink integrations that use a secret."
        );
    }
}

#[derive(clap::Parser)]
pub struct ListCommand {
    #[arg(long, short = 'o', visible_alias = "org")]
    organisation: Option<String>,
}

impl ListCommand {
    pub async fn execute(&self, state: &State) -> anyhow::Result<()> {
        let organisation = organisation(state, &self.organisation).await?;
        let secrets = state
            .grpc_client()
            .list_secrets(&organisation)
            .await
            .context("list secrets")?;
        print_secrets(state, &organisation, secrets);
        Ok(())
    }
}

#[derive(clap::Parser)]
pub struct ShowCommand {
    name: String,

    #[arg(long, short = 'o', visible_alias = "org")]
    organisation: Option<String>,
}

impl ShowCommand {
    pub async fn execute(&self, state: &State) -> anyhow::Result<()> {
        let organisation = organisation(state, &self.organisation).await?;
        let secret = state
            .grpc_client()
            .get_secret(&organisation, &self.name)
            .await
            .context("get secret")?;
        print_secrets(state, &organisation, vec![secret]);
        Ok(())
    }
}

#[derive(clap::Parser)]
pub struct UpdateCommand {
    name: String,

    #[arg(long, short = 'o', visible_alias = "org")]
    organisation: Option<String>,

    #[command(flatten)]
    settings: SettingsArgs,
}

impl UpdateCommand {
    pub async fn execute(&self, state: &State) -> anyhow::Result<()> {
        if self.settings.description.is_none() && self.settings.rotate_after_days.is_none() {
            anyhow::bail!(
                "nothing to change: pass --description and/or --rotate-after-days \
                 (use `forest secret policy` for the use policy)"
            );
        }
        let organisation = organisation(state, &self.organisation).await?;
        let secret = state
            .grpc_client()
            .update_secret(
                &organisation,
                &self.name,
                SecretSettingsRequest {
                    description: self.settings.description.clone(),
                    rotate_after_days: self.settings.rotate_after_days,
                    use_policy: None,
                },
            )
            .await
            .context("update secret")?;
        eprintln!("updated {}", secret.name);
        Ok(())
    }
}

#[derive(clap::Parser)]
pub struct PolicyCommand {
    name: String,

    #[arg(long, short = 'o', visible_alias = "org")]
    organisation: Option<String>,

    /// Replace the policy with these selectors (repeatable): destination:<name>, environment:<name>, project:<name> or integration:<id>, '*' matching any characters. A use matching any one is allowed
    #[arg(long = "allow", value_name = "SELECTOR", conflicts_with = "allow_any")]
    allow: Vec<String>,

    /// Clear the policy, so any destination or integration in the organisation may use the secret
    #[arg(long)]
    allow_any: bool,
}

impl PolicyCommand {
    fn changes_policy(&self) -> bool {
        self.allow_any || !self.allow.is_empty()
    }

    pub async fn execute(&self, state: &State) -> anyhow::Result<()> {
        let organisation = organisation(state, &self.organisation).await?;
        let client = state.grpc_client();
        let secret = if self.changes_policy() {
            let policy = if self.allow_any {
                Vec::new()
            } else {
                self.allow.clone()
            };
            client
                .update_secret(
                    &organisation,
                    &self.name,
                    SecretSettingsRequest {
                        use_policy: Some(policy),
                        ..Default::default()
                    },
                )
                .await
                .context("set the secret's use policy")?
        } else {
            client
                .get_secret(&organisation, &self.name)
                .await
                .context("get secret")?
        };

        match state.config.format {
            OutputFormat::Json => println!("{}", serde_json::to_string_pretty(&secret.use_policy)?),
            _ if secret.use_policy.is_empty() => {
                println!("any use in {organisation}");
            }
            _ => {
                for selector in &secret.use_policy {
                    println!("{selector}");
                }
            }
        }
        Ok(())
    }
}

#[derive(Debug, Serialize, Tabled)]
struct VersionRow {
    #[tabled(rename = "Version")]
    version: i64,
    #[tabled(rename = "Set")]
    set_at: String,
    #[tabled(rename = "Set by")]
    set_by: String,
    #[tabled(rename = "Disabled")]
    disabled: bool,
    #[tabled(rename = "Disabled at")]
    disabled_at: String,
    #[tabled(rename = "Disabled by")]
    disabled_by: String,
}

impl From<SecretVersion> for VersionRow {
    fn from(v: SecretVersion) -> Self {
        Self {
            version: v.version,
            set_at: v.set_at,
            set_by: v.set_by,
            disabled: v.disabled,
            disabled_at: v.disabled_at,
            disabled_by: v.disabled_by,
        }
    }
}

#[derive(clap::Parser)]
pub struct VersionsCommand {
    name: String,

    #[arg(long, short = 'o', visible_alias = "org")]
    organisation: Option<String>,
}

impl VersionsCommand {
    pub async fn execute(&self, state: &State) -> anyhow::Result<()> {
        let organisation = organisation(state, &self.organisation).await?;
        let versions = state
            .grpc_client()
            .list_secret_versions(&organisation, &self.name)
            .await
            .context("list secret versions")?;
        let rows: Vec<VersionRow> = versions.into_iter().map(VersionRow::from).collect();
        let format = &state.config.format;
        if rows.len() == 1 && matches!(format, OutputFormat::Pretty) {
            let mut table = tabled::Table::new(&rows);
            table.with(tabled::settings::Style::rounded());
            println!("{table}");
        } else {
            print!("{}", output::render(format, &rows));
        }
        Ok(())
    }
}

#[derive(clap::Parser)]
pub struct DisableVersionCommand {
    name: String,

    /// The version to disable, from `forest secret versions`
    version: i64,

    #[arg(long, short = 'o', visible_alias = "org")]
    organisation: Option<String>,
}

impl DisableVersionCommand {
    pub async fn execute(&self, state: &State) -> anyhow::Result<()> {
        let organisation = organisation(state, &self.organisation).await?;
        let client = state.grpc_client();
        client
            .disable_secret_version(&organisation, &self.name, self.version)
            .await
            .context("disable secret version")?;
        let secret = client
            .get_secret(&organisation, &self.name)
            .await
            .context("get secret")?;
        eprintln!("disabled version {} of {}", self.version, self.name);
        if secret.latest_version_disabled {
            eprintln!(
                "that is the latest version: every use of secret://{organisation}/{} now fails until \
                 a new value is set with `forest secret set {} -o {organisation}`",
                self.name, self.name
            );
        }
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
    use forest_grpc_interface::SecretUsage;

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
            description: "Forest runs token".into(),
            rotate_after_days: 90,
            rotation_due: true,
            use_policy: vec!["destination:prod-*".into()],
            used_by: vec![SecretUsage {
                kind: "destination".into(),
                name: "prod-eu".into(),
                key: "forest_token".into(),
            }],
            latest_version_disabled: false,
        }
    }

    #[test]
    fn json_lists_metadata_policy_usage_and_the_reference() {
        let rows = vec![SecretRow::from(secret())];
        let json: serde_json::Value =
            serde_json::from_str(&output::render(&OutputFormat::Json, &rows)).unwrap();
        assert_eq!(json[0]["name"], "runs-token");
        assert_eq!(json[0]["version"], 3);
        assert_eq!(json[0]["reference"], "secret://acme/runs-token");
        assert_eq!(json[0]["description"], "Forest runs token");
        assert_eq!(json[0]["rotate_after_days"], 90);
        assert_eq!(json[0]["rotation_due"], true);
        assert_eq!(json[0]["use_policy"][0], "destination:prod-*");
        assert_eq!(json[0]["used_by"][0]["name"], "prod-eu");
        assert_eq!(json[0]["used_by"][0]["key"], "forest_token");
    }

    #[test]
    fn no_rotation_interval_is_null_in_json() {
        let mut s = secret();
        s.rotate_after_days = 0;
        s.rotation_due = false;
        let rows = vec![SecretRow::from(s)];
        let json: serde_json::Value =
            serde_json::from_str(&output::render(&OutputFormat::Json, &rows)).unwrap();
        assert!(json[0]["rotate_after_days"].is_null());
    }

    #[test]
    fn the_table_says_when_rotation_is_due_and_who_uses_it() {
        let rows = vec![SecretRow::from(secret())];
        let text = output::render(&OutputFormat::Pretty, &rows);
        assert!(text.contains("due (every 90d)"), "{text}");
        assert!(
            text.contains("destination:prod-eu (forest_token)"),
            "{text}"
        );
        assert!(text.contains("destination:prod-*"), "{text}");
    }

    #[test]
    fn an_empty_policy_reads_as_any_use() {
        assert_eq!(display_policy(&[]), "any use in the organisation");
    }

    #[test]
    fn name_format_is_just_the_names() {
        let rows = vec![SecretRow::from(secret())];
        assert_eq!(output::render(&OutputFormat::Name, &rows), "runs-token\n");
    }
}
