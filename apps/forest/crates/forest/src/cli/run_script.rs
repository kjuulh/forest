//! `forest run` inline commands: the lines run as one `bash` script, in a
//! `bash` process span, with each output line prefixed by the command name.

use std::process::Stdio;

use anyhow::Context;
use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader};
use tracing::Instrument;

use crate::{
    forest_context::ForestContext,
    models::{CommandName, Project},
    telemetry,
};

pub(super) async fn run_inline(
    items: &[String],
    project: &Project,
    ctx: &ForestContext,
    command_name: &CommandName,
) -> anyhow::Result<()> {
    run(items, project, ctx, command_name)
        .instrument(telemetry::process_span("bash"))
        .await
}

async fn run(
    items: &[String],
    project: &Project,
    ctx: &ForestContext,
    command_name: &CommandName,
) -> anyhow::Result<()> {
    let mut cmd = telemetry::tokio_command("bash");
    cmd.arg("-c")
        .arg(format!(
            "set -e; \n\n # script begins here \n\n{}",
            items.join("\n")
        ))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .current_dir(&project.path)
        .env(ForestContext::get_context_key(), ctx.context_string())
        .env(
            ForestContext::get_tmp_key(),
            ctx.get_tmp().await?.to_string(),
        );

    if let Ok(exe) = std::env::current_exe() {
        cmd.env("forest", exe);
    }

    if let Some(comp) = command_name.to_component() {
        cmd.env(ForestContext::get_component_key(), comp);
    }

    let mut proc = cmd.spawn().context("spawn child")?;

    if let Some(stdout) = proc.stdout.take() {
        forward(stdout, command_name);
    }
    if let Some(stderr) = proc.stderr.take() {
        forward(stderr, command_name);
    }

    let status = proc.wait().await.context("execute subcommand")?;
    telemetry::record_exit(&status);
    if !status.success() {
        anyhow::bail!("command failed");
    }
    Ok(())
}

/// Prints each line of `stream` to stdout as `<command>: <line>`.
fn forward(stream: impl AsyncRead + Unpin + Send + 'static, command_name: &CommandName) {
    let command_name = command_name.clone();
    tokio::spawn(async move {
        let mut reader = BufReader::new(stream).lines();
        while let Ok(Some(line)) = reader.next_line().await {
            println!("{}: {line}", command_name.command_name())
        }
    });
}
