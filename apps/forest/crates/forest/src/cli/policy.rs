use std::path::PathBuf;

use anyhow::Context;
use forest_grpc_interface::PolicyScript;
use forest_policy::{Fixture, Limits, Outcome};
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
pub struct PolicyCommand {
    #[command(subcommand)]
    commands: Commands,
}

#[derive(clap::Subcommand)]
enum Commands {
    /// Compile a Rhai release-decision policy and store it as the organisation's next version (org Admin). Nothing evaluates it yet
    Publish(PublishCommand),
    /// List the organisation's release-decision policies: latest version, hash and status
    List(ListCommand),
    /// Show one version of a policy with its script
    Show(ShowCommand),
    /// Retire a policy (org Admin). Its versions stay readable
    Retire(RetireCommand),
    /// Run a policy script against fixture files locally, without contacting a server. Exits non-zero when any fixture fails
    Test(TestCommand),
}

impl PolicyCommand {
    pub fn is_mutation(&self) -> bool {
        matches!(self.commands, Commands::Publish(_) | Commands::Retire(_))
    }

    pub fn is_local(&self) -> bool {
        matches!(self.commands, Commands::Test(_))
    }

    pub async fn execute(&self, state: &State) -> anyhow::Result<()> {
        match &self.commands {
            Commands::Publish(cmd) => cmd.execute(state).await,
            Commands::List(cmd) => cmd.execute(state).await,
            Commands::Show(cmd) => cmd.execute(state).await,
            Commands::Retire(cmd) => cmd.execute(state).await,
            Commands::Test(cmd) => cmd.execute(),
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
pub struct PublishCommand {
    #[arg(long, short = 'o', visible_alias = "org")]
    organisation: Option<String>,

    /// Policy name: 1-63 characters of a-z, 0-9 and '-', starting with a letter or digit
    #[arg(long)]
    name: String,

    /// The Rhai script, at most 32 KiB
    #[arg(long, value_name = "PATH")]
    file: PathBuf,
}

impl PublishCommand {
    pub async fn execute(&self, state: &State) -> anyhow::Result<()> {
        let script = std::fs::read_to_string(&self.file)
            .with_context(|| format!("read the policy script from {}", self.file.display()))?;
        let organisation = organisation(state, &self.organisation).await?;
        let published = state
            .grpc_client()
            .publish_policy_script(&organisation, &self.name, &script)
            .await
            .context("publish policy")?;
        if published.published {
            eprintln!(
                "published {} version {} (sha256 {})",
                self.name, published.version, published.hash
            );
        } else {
            eprintln!(
                "{} version {} already has this content (sha256 {}); nothing published",
                self.name, published.version, published.hash
            );
        }
        Ok(())
    }
}

#[derive(Debug, Serialize, Tabled)]
struct PolicyRow {
    #[tabled(rename = "Name")]
    name: String,
    #[tabled(rename = "Version")]
    version: u32,
    #[tabled(rename = "Status")]
    status: String,
    #[tabled(rename = "Published")]
    published_at: String,
    #[tabled(rename = "Published by")]
    published_by: String,
    #[tabled(rename = "Retired", display = "display_optional")]
    retired_at: Option<String>,
    #[tabled(rename = "SHA-256")]
    hash: String,
}

fn display_optional(value: &Option<String>) -> String {
    value.clone().unwrap_or_else(|| "-".into())
}

impl From<PolicyScript> for PolicyRow {
    fn from(p: PolicyScript) -> Self {
        Self {
            name: p.name,
            version: p.version,
            status: p.status,
            published_at: p.published_at,
            published_by: p.published_by,
            retired_at: (!p.retired_at.is_empty()).then_some(p.retired_at),
            hash: p.hash,
        }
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
        let rows: Vec<PolicyRow> = state
            .grpc_client()
            .list_policy_scripts(&organisation)
            .await
            .context("list policies")?
            .into_iter()
            .map(PolicyRow::from)
            .collect();
        let format = &state.config.format;
        if rows.is_empty() {
            match format {
                OutputFormat::Json => println!("[]"),
                OutputFormat::Pretty => eprintln!("No policies in {organisation}"),
                _ => {}
            }
            return Ok(());
        }
        print!("{}", output::render(format, &rows));
        Ok(())
    }
}

#[derive(clap::Parser)]
pub struct ShowCommand {
    #[arg(long, short = 'o', visible_alias = "org")]
    organisation: Option<String>,

    #[arg(long)]
    name: String,

    /// A past version; the latest when omitted
    #[arg(long)]
    version: Option<u32>,
}

#[derive(Serialize)]
struct ShownVersion {
    name: String,
    version: u32,
    latest_version: u32,
    status: String,
    hash: String,
    published_at: String,
    published_by: String,
    script: String,
}

impl ShowCommand {
    pub async fn execute(&self, state: &State) -> anyhow::Result<()> {
        let organisation = organisation(state, &self.organisation).await?;
        let response = state
            .grpc_client()
            .get_policy_script(&organisation, &self.name, self.version)
            .await
            .context("show policy")?;
        let policy = response
            .policy_script
            .context("the server returned no policy")?;
        let version = response
            .version
            .context("the server returned no policy version")?;
        let shown = ShownVersion {
            name: policy.name,
            version: version.version,
            latest_version: policy.version,
            status: policy.status,
            hash: version.hash,
            published_at: version.published_at,
            published_by: version.published_by,
            script: version.script,
        };
        if matches!(state.config.format, OutputFormat::Json) {
            println!("{}", serde_json::to_string_pretty(&shown)?);
            return Ok(());
        }
        eprintln!(
            "{} version {} of {} ({}), published {} by {}, sha256 {}",
            shown.name,
            shown.version,
            shown.latest_version,
            shown.status,
            shown.published_at,
            shown.published_by,
            shown.hash
        );
        print!("{}", shown.script);
        if !shown.script.ends_with('\n') {
            println!();
        }
        Ok(())
    }
}

#[derive(clap::Parser)]
pub struct RetireCommand {
    #[arg(long, short = 'o', visible_alias = "org")]
    organisation: Option<String>,

    #[arg(long)]
    name: String,
}

impl RetireCommand {
    pub async fn execute(&self, state: &State) -> anyhow::Result<()> {
        let organisation = organisation(state, &self.organisation).await?;
        let retired = state
            .grpc_client()
            .retire_policy_script(&organisation, &self.name)
            .await
            .context("retire policy")?;
        eprintln!("retired {} at version {}", retired.name, retired.version);
        Ok(())
    }
}

#[derive(clap::Parser)]
pub struct TestCommand {
    /// The Rhai policy script
    script: PathBuf,

    /// Directory of fixture files (*.json): {"release": {...}, "terraform_plan": <terraform show -json>?, "expect": {"outcome": "approve"}}
    #[arg(long, value_name = "DIR")]
    fixtures: PathBuf,
}

impl TestCommand {
    pub fn execute(&self) -> anyhow::Result<()> {
        let source = std::fs::read_to_string(&self.script)
            .with_context(|| format!("read the policy script {}", self.script.display()))?;
        let name = self
            .script
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "policy".into());
        let limits = Limits::default();
        let policy = forest_policy::compile(&name, &source, &limits)?;
        let fixtures = read_fixtures(&self.fixtures)?;

        let results = forest_policy::run_fixtures(&policy, &fixtures, &limits);
        let mut failed = 0;
        for result in &results {
            let got = display_outcome(&result.got.outcome);
            if result.passed() {
                println!("PASS {}: {got} ({})", result.name, result.got.reason);
            } else {
                failed += 1;
                println!(
                    "FAIL {}: expected {}, got {got} ({})",
                    result.name,
                    display_outcome(&result.expected),
                    result.got.reason
                );
            }
            if let Some(error) = &result.error {
                println!("     error: {error}");
            }
        }
        if failed > 0 {
            anyhow::bail!("{failed} of {} fixtures failed", results.len());
        }
        eprintln!("all {} fixtures passed", results.len());
        Ok(())
    }
}

fn read_fixtures(dir: &std::path::Path) -> anyhow::Result<Vec<Fixture>> {
    let mut paths: Vec<PathBuf> = std::fs::read_dir(dir)
        .with_context(|| format!("read the fixtures directory {}", dir.display()))?
        .map(|entry| entry.map(|e| e.path()))
        .collect::<Result<_, _>>()?;
    paths.retain(|p| p.extension().is_some_and(|e| e == "json"));
    paths.sort();
    if paths.is_empty() {
        anyhow::bail!("no *.json fixtures in {}", dir.display());
    }
    paths
        .iter()
        .map(|path| {
            let name = path
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
            let json = std::fs::read_to_string(path)
                .with_context(|| format!("read fixture {}", path.display()))?;
            Fixture::parse(&name, &json)
                .with_context(|| format!("parse fixture {}", path.display()))
        })
        .collect()
}

fn display_outcome(outcome: &Outcome) -> String {
    match outcome {
        Outcome::Approve => "approve".into(),
        Outcome::RequireHuman => "require_human".into(),
        Outcome::Deny => "deny".into(),
        Outcome::Route(route) => format!("route {route}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shipped() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../forest-policy/fixtures")
    }

    #[test]
    fn the_shipped_image_only_policy_passes_its_fixtures() {
        let cmd = TestCommand {
            script: shipped().join("image-only.rhai"),
            fixtures: shipped().join("image-only"),
        };

        cmd.execute().unwrap();
    }

    #[test]
    fn a_policy_that_disagrees_with_a_fixture_fails_the_run() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("always-deny.rhai");
        std::fs::write(&script, "deny(\"never\")").unwrap();

        let err = TestCommand {
            script,
            fixtures: shipped().join("image-only"),
        }
        .execute()
        .unwrap_err();

        assert!(err.to_string().contains("fixtures failed"), "{err}");
    }

    #[test]
    fn an_empty_fixtures_directory_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("p.rhai"), "approve(\"ok\")").unwrap();

        let err = TestCommand {
            script: dir.path().join("p.rhai"),
            fixtures: dir.path().to_path_buf(),
        }
        .execute()
        .unwrap_err();

        assert!(err.to_string().contains("no *.json fixtures"), "{err}");
    }
}
