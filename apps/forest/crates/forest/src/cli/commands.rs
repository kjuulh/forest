//! The top-level subcommands.

use clap::Subcommand;

use super::{
    add, admin::AdminCommand, auth::AuthCommand, bootstrap::BootstrapCommand,
    components::ComponentsCommand, components::generate::GenerateCommand,
    components::publish::PublishCommand, context::ContextCommand, destination::DestinationCommand,
    docs, environment::EnvironmentCommand, global::GlobalCommand, init::InitCommand,
    notifications::NotificationsCommand, organisation::OrganisationCommand, policy,
    project::ProjectCommand, release::ReleaseCommand, run::RunCommand, secret, self_cmd,
    shell::ShellCommand, state, template::TemplateCommand, tmp::TmpCommand, tool::ToolCommand,
    update, validate,
};

#[derive(Subcommand)]
pub(super) enum Commands {
    /// Scaffold a new project or component
    Init(InitCommand),
    /// Add a component dependency to the project
    Add(add::AddCommand),

    /// Generate type-safe code from CUE component spec (forest.component.cue)
    Generate(GenerateCommand),
    /// Publish component to the registry (binary + CUE spec + manifest)
    Publish(PublishCommand),
    /// Validate project config against component specs and check contract coverage
    Validate(validate::ValidateCommand),
    /// Update dependencies to the latest versions matching the spec
    Update(update::UpdateCommand),

    /// Run a project or component command (e.g., forest run status)
    #[command(aliases = ["r"])]
    Run(RunCommand),
    /// Prepare, annotate, and execute releases
    Release(Box<ReleaseCommand>),

    /// Manage projects
    #[command(visible_aliases = ["projects", "proj"], aliases = ["p"])]
    Project(ProjectCommand),
    /// Manage deployment destinations
    #[command(visible_aliases = ["destinations", "dest"], aliases = ["d"])]
    Destination(DestinationCommand),
    /// Manage organisation secrets (write-only values destinations refer to as secret://<org>/<name>)
    #[command(visible_aliases = ["secrets"])]
    Secret(secret::SecretCommand),
    /// Release-decision policies: Rhai scripts stored per organisation and tested locally. Not the guardrails of `forest project policy`
    #[command(visible_aliases = ["policies"])]
    Policy(policy::PolicyCommand),
    /// Reach a project's terraform state outside a release (org Admin): credentials, pull, list, unlock
    State(state::StateCommand),
    /// Manage environments (dev, staging, prod)
    #[command(visible_aliases = ["environments", "env"], aliases = ["e"])]
    Environment(EnvironmentCommand),
    /// Manage organisations and members
    #[command(visible_aliases = ["organisations", "org", "orgs"], aliases = ["o"])]
    Organisation(OrganisationCommand),
    /// Manage and listen for notifications
    #[command(visible_aliases = ["notification", "notif"], aliases = ["n"])]
    Notifications(NotificationsCommand),

    /// Browse and manage components (list, init)
    #[command(visible_aliases = ["component", "comp"], aliases = ["c"])]
    Components(ComponentsCommand),

    /// Show comprehensive documentation and manpages
    Docs(docs::DocsCommand),

    /// Admin operations (server status, diagnostics)
    #[command(hide = true)]
    Admin(AdminCommand),
    /// Authenticate and manage credentials
    Auth(AuthCommand),
    /// Manage named server+auth profiles (like kubectl context)
    #[command(visible_aliases = ["contexts", "ctx"])]
    Context(ContextCommand),
    /// Helper commands for authoring tool manifests.
    Tool(ToolCommand),
    /// Render templates
    #[command(hide = true)]
    Template(TemplateCommand),
    /// Manage global user configuration
    #[command(hide = true)]
    Global(GlobalCommand),
    /// Print shell integration script — `eval "$(forest shell zsh)"` in your rc file.
    Shell(ShellCommand),
    /// Manage temporary directories
    #[command(hide = true)]
    Tmp(TmpCommand),

    /// Publish all in-repo workspace components in dependency order (dev helper)
    #[command(hide = true)]
    Bootstrap(BootstrapCommand),

    /// Update the forest CLI itself (`self update` / `self check`)
    #[command(name = "self")]
    Self_(self_cmd::SelfCommand),
}
