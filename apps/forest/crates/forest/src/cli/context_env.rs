//! The active context's effects before a command runs: the `CUE_REGISTRY`
//! overlay and the banner naming a non-default context.

use super::{Command, commands::Commands};

pub(super) fn apply_context_env_overlay(cli: &Command) {
    if std::env::var_os("CUE_REGISTRY").is_some() {
        return;
    }
    let Ok(store) = crate::contexts::ContextStore::from_env() else {
        return;
    };
    let Ok(Some(entry)) = store.try_resolve(cli.config.context.as_deref()) else {
        return;
    };
    let Some(registry) = crate::contexts::derive_cue_registry(&entry.server) else {
        return;
    };
    // SAFETY: we're at the top of `execute()`, before any other
    // thread has been spawned (Mad / tokio runtime have not yet
    // touched env). `std::env::set_var` is marked unsafe in newer
    // Rust precisely because of cross-thread races; here there are
    // none.
    unsafe {
        std::env::set_var("CUE_REGISTRY", registry);
    }
}

pub(super) fn maybe_print_context_banner(cli: &Command) {
    use std::io::IsTerminal;
    let Some(command) = cli.command.as_ref() else {
        return;
    };
    if !is_server_mutation(command) {
        return;
    }
    if !std::io::stderr().is_terminal() {
        return;
    }
    let Ok(store) = crate::contexts::ContextStore::from_env() else {
        return;
    };
    let Ok(Some(entry)) = store.try_resolve(cli.config.context.as_deref()) else {
        return;
    };
    if entry.name == "default" {
        return;
    }

    if std::env::var_os("NO_COLOR").is_some() {
        eprintln!("◆ {}", entry.name);
    } else {
        eprintln!("\x1b[2m◆\x1b[0m \x1b[1;36m{}\x1b[0m", entry.name);
    }
}

fn is_server_mutation(command: &Commands) -> bool {
    match command {
        Commands::Publish(_) | Commands::Release(_) | Commands::Bootstrap(_) => true,
        Commands::Auth(cmd) => cmd.is_mutation(),
        Commands::Project(cmd) => cmd.is_mutation(),
        Commands::Destination(cmd) => cmd.is_mutation(),
        Commands::Secret(cmd) => cmd.is_mutation(),
        Commands::Policy(cmd) => cmd.is_mutation(),
        Commands::State(cmd) => cmd.is_mutation(),
        Commands::Environment(cmd) => cmd.is_mutation(),
        Commands::Organisation(cmd) => cmd.is_mutation(),
        Commands::Notifications(cmd) => cmd.is_mutation(),
        Commands::Components(cmd) => cmd.is_mutation(),
        Commands::Init(_)
        | Commands::Add(_)
        | Commands::Generate(_)
        | Commands::Validate(_)
        | Commands::Update(_)
        | Commands::Run(_)
        | Commands::Docs(_)
        | Commands::Admin(_)
        | Commands::Context(_)
        | Commands::Tool(_)
        | Commands::Template(_)
        | Commands::Global(_)
        | Commands::Shell(_)
        | Commands::Tmp(_)
        | Commands::Self_(_) => false,
    }
}
