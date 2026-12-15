use std::fmt::Display;

use forest_release_intents_proto::forest::v1 as wire;

use crate::{cli::output, grpc::GrpcClientState, state::State};

#[derive(clap::Args)]
#[command(after_help = "Both commands require the platform service account token in FOREST_TOKEN.")]
pub(super) struct ProjectionCommand {
    #[command(subcommand)]
    command: Commands,
}

#[derive(clap::Subcommand)]
enum Commands {
    /// Show desired settings, effective settings, and environment overrides.
    Get,
    /// Replace the desired settings. Requires an explicit --context.
    Set(SetCommand),
}

#[derive(clap::Args)]
struct SetCommand {
    /// Revision returned by `forest admin projection get`; use 0 for the first change.
    #[arg(long, value_parser = clap::value_parser!(i64).range(0..))]
    expected_revision: i64,

    /// Why the settings are changing. This is recorded; do not include secrets.
    #[arg(long, value_parser = clap::builder::NonEmptyStringValueParser::new())]
    reason: String,

    /// Generation to run. Otherwise explicitly pass --disable.
    #[arg(long, required_unless_present = "disable", value_parser = clap::value_parser!(i64).range(1..))]
    generation: Option<i64>,

    /// Stop the projection and use authoritative reads.
    #[arg(id = "disable", long = "disable", conflicts_with = "generation")]
    _disable: bool,

    /// Use authoritative reads even while running a generation (defaults to true).
    #[arg(long, requires = "generation")]
    strong_reads: Option<bool>,

    /// Request activation of the selected generation after it is ready.
    #[arg(long, requires = "generation")]
    activate: bool,
}

impl ProjectionCommand {
    pub(super) fn is_set(&self) -> bool {
        matches!(self.command, Commands::Set(_))
    }

    pub(super) async fn execute(&self, state: &State) -> anyhow::Result<()> {
        let client = state.grpc_client();
        let settings = match &self.command {
            Commands::Get => client.get_projection_settings().await?,
            Commands::Set(cmd) => {
                client
                    .set_projection_settings(wire::SetProjectionSettingsRequest {
                        expected_revision: Some(cmd.expected_revision),
                        desired: Some(wire::ProjectionSettingsValues {
                            generation: cmd.generation,
                            strong_reads: cmd.strong_reads.unwrap_or(true),
                            activate: cmd.activate,
                            ..Default::default()
                        })
                        .into(),
                        reason: cmd.reason.clone(),
                        ..Default::default()
                    })
                    .await?
            }
        };
        let row = SettingsRow {
            revision: settings.revision,
            desired_generation: settings.desired.generation,
            desired_strong_reads: settings.desired.strong_reads,
            desired_activate: settings.desired.activate,
            effective_generation: settings.effective.generation,
            effective_strong_reads: settings.effective.strong_reads,
            effective_activate: settings.effective.activate,
            override_generation: settings.overrides.generation,
            override_strong_reads: settings.overrides.strong_reads,
            override_activate: settings.overrides.activate,
            override_disabled: settings.overrides.disabled,
        };
        print!("{}", output::render(&state.config.format, &[row]));
        Ok(())
    }
}

#[derive(serde::Serialize, tabled::Tabled)]
struct SettingsRow {
    #[tabled(rename = "Revision")]
    revision: i64,
    #[tabled(rename = "Desired generation", display = "display_optional")]
    desired_generation: Option<i64>,
    #[tabled(rename = "Desired strong reads")]
    desired_strong_reads: bool,
    #[tabled(rename = "Desired activation")]
    desired_activate: bool,
    #[tabled(rename = "Effective generation", display = "display_optional")]
    effective_generation: Option<i64>,
    #[tabled(rename = "Effective strong reads")]
    effective_strong_reads: bool,
    #[tabled(rename = "Effective activation")]
    effective_activate: bool,
    #[tabled(rename = "Generation override", display = "display_optional")]
    override_generation: Option<i64>,
    #[tabled(rename = "Strong reads override", display = "display_optional")]
    override_strong_reads: Option<bool>,
    #[tabled(rename = "Activation override", display = "display_optional")]
    override_activate: Option<bool>,
    #[tabled(rename = "Emergency disable override")]
    override_disabled: bool,
}

fn display_optional<T: Display>(value: &Option<T>) -> String {
    value.as_ref().map_or_else(|| "-".into(), ToString::to_string)
}
