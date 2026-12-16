//! A separate workspace for an operator-pinned proposal. Unlike intake it
//! retains the empty HTTP backend and never accepts a snapshot from source.
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Weak},
};

use anyhow::{Context, ensure};
use forest_domain::native_route::{
    Route,
    bootstrap::{Root, proposal::Proposal},
};
use tokio::process::Command;

use super::super::{approved_plan, module_mirror, read_plan};
use super::{CATALOG, Grant, Input, OpenTofu, digest, worker};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Plan,
    Apply,
}

impl Phase {
    pub fn mode(self) -> &'static str {
        match self {
            Self::Plan => "plan",
            Self::Apply => "deploy",
        }
    }
}

pub struct Run<'a> {
    pub grant: Grant,
    pub root: Root,
    pub contract: &'a Proposal,
    pub phase: Phase,
    work: Arc<worker::Workspace>,
    engine: OpenTofu,
    lock: String,
}

impl<'a> Run<'a> {
    pub async fn prepare(
        route: &'a Route,
        profile: &str,
        phase: Phase,
        files: Vec<(PathBuf, String)>,
    ) -> anyhow::Result<Self> {
        let contract = route.proposal().context("missing bootstrap proposal")?;
        let root = Root::named(&route.destination).context("unknown bootstrap destination")?;
        let pins = route.proposal_files()?;
        worker::check_worker()?;
        let engine = OpenTofu::select(
            Path::new(CATALOG),
            Some(profile),
            route.project_id,
            &route.environment,
        )
        .await?
        .context("missing proposal engine")?;
        ensure!(
            engine
                .identity()
                .starts_with("opentofu-1.13.11 linux_amd64 sha256:"),
            "unexpected proposal engine"
        );
        let work = worker::workspace()?;
        let source = work.path().join("source");
        worker::stage_files(&source, files, pins, false)?;
        worker::configure_providers(work.path(), Path::new(worker::PROVIDERS))?;
        module_mirror::stage_modules(&source, None)?;
        let lock = std::fs::read_to_string(source.join(".terraform.lock.hcl"))?;
        ensure!(
            pins.get(".terraform.lock.hcl") == Some(&digest(lock.as_bytes())),
            "proposal lock changed"
        );
        let (name, version) = match phase {
            Phase::Plan => ("plan", contract.plan_version),
            Phase::Apply => ("apply", contract.apply_version),
        };
        let grant = Grant {
            organisation: route.organisation.clone(),
            destination: route.destination.clone(),
            name: format!("forest-iac-{}-{name}", route.destination),
            version,
            input: Input::Aws,
            workspace: Weak::new(),
        };
        Ok(Self {
            grant,
            root,
            contract,
            phase,
            work,
            engine,
            lock,
        })
    }

    pub fn init(&self) -> Command {
        let mut cmd = self.work.command(self.engine.executable());
        cmd.args(["init", "-input=false", "-lockfile=readonly"]);
        cmd
    }

    pub fn action(&self) -> anyhow::Result<Command> {
        ensure!(
            std::fs::read(self.work.path().join("source/.terraform.lock.hcl"))?
                == self.lock.as_bytes(),
            "provider lock changed"
        );
        let mut cmd = self.work.command(self.engine.executable());
        let roles = match self.phase {
            Phase::Plan => {
                for (name, value) in &self.contract.inputs {
                    cmd.env(format!("TF_VAR_{name}"), value);
                }
                cmd.args([
                    "plan",
                    "-input=false",
                    "-refresh=true",
                    "-out=../proposal.tfplan",
                ]);
                for address in &self.contract.targets {
                    cmd.arg(format!("-target={address}"));
                }
                &self.contract.plan_role_arns
            }
            Phase::Apply => {
                cmd.args(["apply", "-input=false", "../proposal.tfplan"]);
                &self.contract.apply_role_arns
            }
        };
        cmd.env("TF_VAR_forest_role_arns", serde_json::to_string(roles)?);
        Ok(cmd)
    }

    pub fn show(&self) -> Command {
        let mut cmd = self.work.command(self.engine.executable());
        cmd.args(["show", "-json", "-no-color", "../proposal.tfplan"])
            .stdout(Stdio::piped());
        cmd
    }

    pub async fn saved(&self) -> anyhow::Result<(Vec<u8>, String)> {
        ensure!(
            self.phase == Phase::Plan,
            "cannot replace the approved plan"
        );
        let bytes = read_plan(
            &self.work.path().join("proposal.tfplan"),
            Some(&self.engine),
        )
        .await?;
        Ok((bytes, self.lock.clone()))
    }

    pub fn restore(&self, bytes: &[u8], lock: Option<&str>) -> anyhow::Result<()> {
        ensure!(
            self.phase == Phase::Apply && lock == Some(&self.lock),
            "proposal provider lock mismatch"
        );
        let plan = approved_plan(bytes, Some(&self.engine))?;
        worker::private_file(&self.work.path().join("proposal.tfplan"), plan)
    }

    pub async fn verify_approved_bytes(&self, bytes: &[u8]) -> anyhow::Result<()> {
        let current = read_plan(
            &self.work.path().join("proposal.tfplan"),
            Some(&self.engine),
        )
        .await?;
        ensure!(current == bytes, "approved plan changed during inspection");
        Ok(())
    }

    pub fn close(self) -> anyhow::Result<()> {
        Arc::into_inner(self.work)
            .context("proposal workspace still in use")?
            .close()
    }
}
