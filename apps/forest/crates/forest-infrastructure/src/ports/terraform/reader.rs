use std::{
    collections::{BTreeMap, HashMap},
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Weak},
};

use anyhow::{Context, ensure};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tokio::process::Command;
use uuid::Uuid;

use super::{CATALOG, MODULE_CATALOG, ModuleMirror, OpenTofu, PROFILE_KEY};

pub mod proposal;

pub const KEY: &str = "forest_native_preview";
pub use activation::check_activation;

pub fn reserved(name: &str) -> bool {
    if name == hubspot::READER_SECRET {
        return true;
    }
    [
        "forest-iac-",
        "forest-cloudflare-",
        "forest-stripe-es-",
        "forest-stripe-dk-",
        "forest-linear-agents-",
        "forest-platform-dev-inputs-",
        "forest-core-dev-",
        "forest-core-prod-",
        "forest-vercel-core-",
        "forest-algolia-core-",
    ]
    .iter()
    .any(|prefix| name.starts_with(prefix))
}

#[derive(Deserialize)]
#[cfg_attr(test, derive(serde::Serialize))]
#[serde(deny_unknown_fields)]
struct Approval {
    organisation: String,
    project_id: Uuid,
    destination_id: Uuid,
    destination: String,
    environment: String,
    artifact: Uuid,
    git_sha: String,
    state_id: String,
    state_version: i64,
    state_sha256: String,
    inventory_sha256: String,
    reader_review_sha256: String,
    #[serde(default)]
    account_id: String,
    #[serde(default)]
    plan_role_arns: Option<bootstrap::Roles>,
    bootstrap_outputs_sha256: Option<String>,
    inputs: HashMap<String, String>,
    #[serde(default)]
    core_public_inputs: BTreeMap<String, serde_json::Value>,
    engine: String,
    files: BTreeMap<String, String>,
    modules: Option<serde_json::Value>,
    versions: BTreeMap<String, i64>,
    changes: BTreeMap<String, Vec<String>>,
    managed: usize,
}

pub struct Request<'a> {
    pub organisation: &'a str,
    pub project_id: Uuid,
    pub destination_id: Uuid,
    pub destination: &'a str,
    pub environment: &'a str,
    pub artifact: Uuid,
    pub git_sha: &'a str,
    pub policy_sha256: &'a str,
    pub metadata: &'a HashMap<String, String>,
}

pub struct Grant {
    organisation: String,
    destination: String,
    name: String,
    version: i64,
    input: Input,
    workspace: Weak<worker::Workspace>,
}

#[derive(Clone, Copy)]
enum Input {
    Aws,
    Cloudflare,
    Vercel,
    Algolia,
    CoreInputs,
    PlatformInputs,
    Stripe(&'static str),
}

impl Preview {
    pub fn state_version(&self) -> i64 {
        self.approval.state_version
    }
}

impl Grant {
    pub fn organisation(&self) -> &str {
        &self.organisation
    }
    pub fn name(&self) -> &str {
        &self.name
    }
    pub fn version(&self) -> i64 {
        self.version
    }
    pub fn destination(&self) -> &str {
        &self.destination
    }

    pub fn inject(&self, command: &mut Command, value: &str) -> anyhow::Result<()> {
        ensure!(!value.trim().is_empty(), "empty reader input");
        match self.input {
            Input::Aws => {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Pair<'a> {
                    access_key_id: &'a str,
                    secret_access_key: &'a str,
                }
                let pair: Pair<'_> = serde_json::from_str(value)
                    .map_err(|_| anyhow::anyhow!("invalid reader pair"))?;
                ensure!(
                    !pair.access_key_id.trim().is_empty()
                        && !pair.secret_access_key.trim().is_empty(),
                    "incomplete reader pair"
                );
                command
                    .env("AWS_ACCESS_KEY_ID", pair.access_key_id)
                    .env("AWS_SECRET_ACCESS_KEY", pair.secret_access_key);
            }
            Input::Cloudflare => {
                command.env("CLOUDFLARE_API_TOKEN", value);
            }
            Input::Vercel => {
                command.env("VERCEL_API_TOKEN", value);
            }
            Input::Algolia => {
                command.env("ALGOLIA_API_KEY", value);
            }
            Input::CoreInputs => {
                if self.destination == core_dev::DESTINATION {
                    core_dev::validate_inputs(value)?;
                } else {
                    expansion::validate_core_prod_inputs(value)?;
                }
                self.private_inputs(command, &self.destination, value.as_bytes())?;
            }
            Input::PlatformInputs => {
                expansion::validate_platform_dev_inputs(value)?;
                self.private_inputs(command, &self.destination, value.as_bytes())?;
            }
            Input::Stripe(variable) => {
                ensure!(
                    stripe::Mode::for_destination(&self.destination)
                        .is_none_or(|mode| mode.accepts_key(value)),
                    "Stripe preview credential has the wrong mode or key type"
                );
                self.private_inputs(
                    command,
                    variable,
                    &serde_json::to_vec(&BTreeMap::from([(variable, value)]))?,
                )?;
            }
        }
        Ok(())
    }

    fn private_inputs(
        &self,
        command: &mut Command,
        name: &str,
        bytes: &[u8],
    ) -> anyhow::Result<()> {
        // A grant may outlive the workspace for settlement checks.
        let workspace = self
            .workspace
            .upgrade()
            .context("preview workspace closed")?;
        let file = format!("{name}.tfvars.json");
        worker::private_file(&workspace.path().join("inputs").join(&file), bytes)?;
        command.arg(format!("-var-file=../inputs/{file}"));
        Ok(())
    }
}

fn public_input(key: &str, value: &str) -> bool {
    match key {
        "stripe_es_webhook_managed" | "stripe_dk_ingest_enabled" | "stripe_dk_webhook_managed" => {
            matches!(value, "true" | "false")
        }
        _ => !key.starts_with("stripe_") && !value.starts_with("secret://"),
    }
}

impl Approval {
    fn admit(&self, request: &Request<'_>) -> anyhow::Result<Vec<Grant>> {
        let d = &self.destination;
        ensure!(
            self.organisation == request.organisation
                && self.project_id == request.project_id
                && self.destination_id == request.destination_id
                && d == request.destination
                && self.environment == request.environment
                && self.artifact == request.artifact
                && self.git_sha == request.git_sha,
            "native preview identity mismatch"
        );
        self.check_policy()?;
        ensure!(
            request.metadata.get(KEY).is_some_and(|s| s == "required")
                && request.metadata.contains_key(PROFILE_KEY)
                && request.metadata.len() == self.inputs.len() + 2
                && self
                    .inputs
                    .iter()
                    .all(|(k, v)| request.metadata.get(k) == Some(v)),
            "native preview inputs differ from approval"
        );
        self.versions
            .iter()
            .map(|(name, version)| {
                Ok(Grant {
                    organisation: self.organisation.clone(),
                    destination: d.clone(),
                    name: name.clone(),
                    version: *version,
                    input: self.input(name).context("unexpected reader grant")?,
                    workspace: Weak::new(),
                })
            })
            .collect()
    }

    fn input(&self, name: &str) -> Option<Input> {
        if let Some(mode) = stripe::Mode::for_destination(&self.destination) {
            return mode.input(name);
        }
        if self.destination == core_dev::DESTINATION {
            return core_dev::input(name);
        }
        if self.expansion_account().is_some() {
            return expansion::grants(&self.destination, &self.environment)?
                .iter()
                .find_map(|&(allowed, input)| (allowed == name).then_some(input));
        }
        let plan = name.strip_suffix("-plan");
        let kind = plan
            .unwrap_or(name)
            .strip_suffix(self.destination.as_str())?
            .strip_suffix('-')?;
        match (kind, plan.is_some()) {
            ("forest-iac", true) => Some(Input::Aws),
            ("forest-cloudflare", true) => Some(Input::Cloudflare),
            ("forest-stripe-es", true) => Some(Input::Stripe("stripe_es_admin_api_key")),
            ("forest-stripe-dk", true) => Some(Input::Stripe("stripe_dk_admin_api_key")),
            ("forest-stripe-es-ingest", false) => {
                Some(Input::Stripe("stripe_es_ingest_restricted_api_key"))
            }
            ("forest-stripe-dk-ingest", false) => {
                Some(Input::Stripe("stripe_dk_ingest_restricted_api_key"))
            }
            _ => None,
        }
    }

    fn expansion_account(&self) -> Option<&'static str> {
        match self.destination.as_str() {
            "finance" => Some("811822680778"),
            "platform-dev" => Some("618060699933"),
            "platform-prod" => Some("462774209206"),
            "core-prod" => Some("189949407637"),
            _ => None,
        }
    }

    fn check_expansion(&self) -> anyhow::Result<()> {
        let Some(account) = self.expansion_account() else {
            return Ok(());
        };
        let grants = expansion::grants(&self.destination, &self.environment)
            .context("unapproved native preview environment")?;
        ensure!(
            self.organisation == "understory"
                && account == self.account_id
                && self.versions.len() == grants.len()
                && grants
                    .iter()
                    .all(|(name, _)| self.versions.contains_key(*name)),
            "native preview requires its account and exact plan grants"
        );
        ensure!(
            self.inputs.keys().all(|key| !matches!(
                key.as_str(),
                "linear_agent_oauth_credentials"
                    | "incident_io_endpoint"
                    | "CLOUDFLARE_API_TOKEN"
                    | "cloudflare_api_token"
                    | "cloudflare_token"
            )),
            "private preview inputs cannot come from destination metadata"
        );
        if self.destination == "core-prod" {
            core_dev::check_private_metadata(self)?;
            ensure!(
                !self.inputs.contains_key("manage_upstash")
                    && self
                        .inputs
                        .get("ALGOLIA_APP_ID")
                        .is_some_and(|id| !id.trim().is_empty())
                    && !self.changes.keys().any(|addr| core_dev::skipped(addr)),
                "Core prod requires its public app ID and unmanaged Upstash"
            );
        }
        Ok(())
    }

    fn check_policy(&self) -> anyhow::Result<()> {
        if self.destination == core_dev::DESTINATION {
            core_dev::check(self)?;
        }
        self.check_expansion()?;
        core_dev::check_public_projection(self)?;
        ensure!(
            self.state_version > 0
                && self.reader_review_sha256.len() == 64
                && self
                    .reader_review_sha256
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit()),
            "missing state version or reader privilege review"
        );
        ensure!(
            self.inputs.iter().all(|(k, v)| !matches!(
                k.as_str(),
                KEY | PROFILE_KEY
                    | "aws_credentials"
                    | "aws_role_arn"
                    | "forest_role_arn"
                    | "forest_role_arns"
                    | "aws_access_key_id"
                    | "aws_secret_access_key"
                    | "aws_session_token"
                    | "aws_profile"
            ) && public_input(k, v)),
            "unapproved native preview input"
        );
        if let Some(mode) = stripe::Mode::for_destination(&self.destination) {
            mode.check(self)?;
        } else {
            ensure!(
                self.managed > 0 && bootstrap::valid_target(self),
                "native preview account or inventory mismatch"
            );
            ensure!(
                self.versions
                    .contains_key(&format!("forest-iac-{}-plan", self.destination)),
                "missing AWS reader grant"
            );
        }
        ensure!(
            self.versions
                .iter()
                .all(|(name, version)| *version > 0 && self.input(name).is_some()),
            "invalid reader grant"
        );
        Ok(())
    }

    fn plan_inputs(&self, command: &mut Command) {
        for (name, value) in &self.inputs {
            if core_destination(&self.destination) && name == "ALGOLIA_APP_ID" {
                command.env("ALGOLIA_APP_ID", value);
            } else {
                command.env(format!("TF_VAR_{name}"), value);
            }
        }
        if let Some(roles) = &self.plan_role_arns {
            command.env("TF_VAR_forest_role_arns", roles.json());
        } else if stripe::Mode::for_destination(&self.destination).is_none() {
            command.env("TF_VAR_forest_role_arn", self.role_arn());
        }
    }

    fn role_arn(&self) -> String {
        let mut arn = format!("arn:aws:iam::{}:role/ForestNative", self.account_id);
        for part in self.destination.split('-') {
            let mut chars = part.chars();
            if let Some(first) = chars.next() {
                arn.push(first.to_ascii_uppercase());
                arn.push_str(chars.as_str());
            }
        }
        arn.push_str("Plan");
        arn
    }
}

mod activation;
mod bootstrap;
mod core_dev;
mod expansion;
pub mod hubspot;
mod inventory;
mod stripe;
mod worker;

fn core_destination(destination: &str) -> bool {
    matches!(destination, core_dev::DESTINATION | "core-prod")
}

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

pub struct Preview {
    approval: Approval,
    pub grants: Vec<Grant>,
    engine: OpenTofu,
    work: Arc<worker::Workspace>,
}

impl Preview {
    pub async fn prepare(
        request: Request<'_>,
        files: Vec<(PathBuf, String)>,
        admitted_until: chrono::DateTime<chrono::Utc>,
    ) -> anyhow::Result<(Self, chrono::DateTime<chrono::Utc>)> {
        let destination = request.destination_id;
        let policy = request.policy_sha256.to_owned();
        let (approval, expiry) = tokio::task::spawn_blocking(move || {
            let cleared = activation::load(destination, &policy)?;
            worker::check_worker()?;
            anyhow::Ok(cleared)
        })
        .await??;
        // A worker-local clearance may be shorter, never longer, than
        // the authority frozen on the intent and checked at dispatch.
        let expiry = admitted_until.min(expiry);
        ensure!(chrono::Utc::now() < expiry, "preview clearance expired");
        let mut grants = approval.admit(&request)?;
        let engine = OpenTofu::select(
            Path::new(CATALOG),
            request.metadata.get(PROFILE_KEY).map(String::as_str),
            request.project_id,
            request.environment,
        )
        .await?
        .context("native preview requires a pinned engine")?;
        ensure!(
            engine.identity() == approval.engine
                && engine
                    .identity()
                    .starts_with("opentofu-1.13.11 linux_amd64 sha256:"),
            "unapproved native engine"
        );
        ensure!(chrono::Utc::now() < expiry, "preview clearance expired");
        let mirror = if let Some(modules) = &approval.modules {
            Some(
                ModuleMirror::select(
                    Path::new(MODULE_CATALOG),
                    Some(&modules.to_string()),
                    request.project_id,
                    request.environment,
                )
                .await?
                .context("missing private module pins")?,
            )
        } else {
            None
        };
        tokio::task::spawn_blocking(move || {
            let work = worker::workspace()?;
            approval.stage(&work.path().join("source"), files)?;
            worker::configure_providers(work.path(), Path::new(worker::PROVIDERS))?;
            ensure!(chrono::Utc::now() < expiry, "preview clearance expired");
            super::module_mirror::stage_modules(&work.path().join("source"), mirror.as_ref())?;
            ensure!(chrono::Utc::now() < expiry, "preview clearance expired");
            for grant in &mut grants {
                if matches!(
                    grant.input,
                    Input::Stripe(_) | Input::CoreInputs | Input::PlatformInputs
                ) {
                    grant.workspace = Arc::downgrade(&work);
                }
            }
            Ok((
                Self {
                    approval,
                    grants,
                    engine,
                    work,
                },
                expiry,
            ))
        })
        .await?
    }

    pub fn check_snapshot(&self, state_id: &str, state: &str) -> anyhow::Result<()> {
        ensure!(
            state_id == self.approval.state_id
                && digest(state.as_bytes()) == self.approval.state_sha256,
            "native preview state changed"
        );
        Ok(())
    }

    pub fn stage_snapshot(&self, state_id: &str, state: &str) -> anyhow::Result<()> {
        self.check_snapshot(state_id, state)?;
        if core_destination(&self.approval.destination) {
            core_dev::check_seed(state)?;
        }
        worker::private_file(
            &self.work.path().join("terraform.tfstate"),
            state.as_bytes(),
        )
    }

    // Recheck the disposable inputs after each writer, before the next
    // handoff. A missing snapshot must not turn into an empty-state plan.
    fn check_files(&self) -> anyhow::Result<()> {
        worker::check_inputs(
            self.work.path(),
            &self.approval.state_sha256,
            &self.approval.files[".terraform.lock.hcl"],
        )
    }

    pub fn init(&self) -> Command {
        let mut cmd = self.work.command(self.engine.executable());
        cmd.args(["init", "-input=false", "-lock=false", "-lockfile=readonly"]);
        // Both bootstrap roots have local child modules. stage_modules has
        // already rejected every non-local source when no mirror was cleared.
        if self.approval.modules.is_none() && self.approval.plan_role_arns.is_none() {
            cmd.arg("-get=false");
        }
        cmd
    }

    pub fn plan(&self) -> anyhow::Result<Command> {
        self.check_files()?;
        let mut cmd = self.work.command(self.engine.executable());
        self.approval.plan_inputs(&mut cmd);
        cmd.args([
            "plan",
            "-input=false",
            "-refresh=true",
            "-lock=false",
            "-out=../review.tfplan",
        ]);
        if !self.approval.core_public_inputs.is_empty() {
            let path = "inputs/core-public.tfvars.json";
            worker::private_file(
                &self.work.path().join(path),
                &serde_json::to_vec(&self.approval.core_public_inputs)?,
            )?;
            cmd.arg(format!("-var-file=../{path}"));
        }
        Ok(cmd)
    }

    /// Inspection is a separate child: the server must fence it just like plan.
    pub fn show(&self) -> anyhow::Result<Command> {
        self.check_files()?;
        std::fs::remove_dir_all(self.work.path().join("inputs"))?;
        let mut cmd = self.work.command(self.engine.executable());
        cmd.args(["show", "-json", "../review.tfplan"])
            .stdout(Stdio::piped());
        Ok(cmd)
    }

    /// The caller can only settle a successful comparison after teardown.
    pub fn compare(self, output: &[u8]) -> anyhow::Result<String> {
        let report = self.approval.compare(output)?;
        Arc::try_unwrap(self.work)
            .map_err(|_| anyhow::anyhow!("preview workspace still in use"))?
            .close()?;
        Ok(report)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    pub(super) fn approval() -> Approval {
        Approval {
            organisation: "example".into(),
            destination: "example-dev".into(),
            environment: "dev".into(),
            project_id: Uuid::nil(),
            destination_id: Uuid::max(),
            artifact: Uuid::from_u128(42),
            git_sha: "b".repeat(40),
            account_id: "123456789012".into(),
            plan_role_arns: None,
            bootstrap_outputs_sha256: None,
            state_version: 1,
            reader_review_sha256: digest(b"reviewed"),
            inventory_sha256: digest(b"terraform_data.example"),
            state_id: "dev.example".into(),
            state_sha256: digest(b"reviewed"),
            inputs: HashMap::from([("aws_account_id".into(), "123456789012".into())]),
            core_public_inputs: BTreeMap::new(),
            engine: "pinned".into(),
            files: BTreeMap::new(),
            modules: None,
            managed: 1,
            changes: BTreeMap::from([("terraform_data.example".into(), vec!["create".into()])]),
            versions: BTreeMap::from([("forest-iac-example-dev-plan".into(), 1)]),
        }
    }

    #[test]
    fn another_project_or_artifact_and_writer_or_ambient_inputs_are_not_admitted() {
        let mut a = approval();
        let mut metadata = a.inputs.clone();
        metadata.insert(KEY.into(), "required".into());
        metadata.insert(PROFILE_KEY.into(), "[]".into());
        let mut request = Request {
            organisation: "example",
            destination: "example-dev",
            environment: "dev",
            project_id: a.project_id,
            destination_id: a.destination_id,
            artifact: a.artifact,
            git_sha: &a.git_sha,
            policy_sha256: &digest(b"approved"),
            metadata: &metadata,
        };
        let grant = a.admit(&request).unwrap().pop().unwrap();
        let mut command = Command::new("unused");
        command.env_clear();
        grant
            .inject(
                &mut command,
                r#"{"access_key_id":"test","secret_access_key":"sample"}"#,
            )
            .unwrap();
        let vars: Vec<_> = command
            .as_std()
            .get_envs()
            .map(|(k, _)| k.to_str().unwrap())
            .collect();
        assert_eq!(vars, ["AWS_ACCESS_KEY_ID", "AWS_SECRET_ACCESS_KEY"]);
        request.project_id = Uuid::max();
        assert!(a.admit(&request).is_err());
        request.project_id = a.project_id;
        request.artifact = Uuid::nil();
        assert!(a.admit(&request).is_err());
        request.artifact = a.artifact;
        request.git_sha = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        assert!(a.admit(&request).is_err());
        request.git_sha = &a.git_sha;
        request.destination_id = Uuid::nil();
        assert!(a.admit(&request).is_err());
        request.destination_id = a.destination_id;
        let mut stripe = metadata.clone();
        let key = "stripe_es_admin_api_key";
        stripe.insert(key.into(), "unapproved".into());
        a.inputs.insert(key.into(), "unapproved".into());
        request.metadata = &stripe;
        assert!(a.admit(&request).is_err());
        a.inputs.remove(key);
        request.metadata = &metadata;
        a.versions.insert("forest-iac-example-dev-apply".into(), 2);
        assert!(a.admit(&request).is_err());
        a.versions.remove("forest-iac-example-dev-apply");
        let mut extra = metadata.clone();
        extra.insert("aws_credentials".into(), "server".into());
        a.inputs.insert("aws_credentials".into(), "server".into());
        request.metadata = &extra;
        assert!(a.admit(&request).is_err());
    }

    #[test]
    fn data_count_flags_are_public_booleans_but_stripe_credentials_are_not() {
        let mut a = approval();
        for flag in [
            "stripe_es_webhook_managed",
            "stripe_dk_ingest_enabled",
            "stripe_dk_webhook_managed",
        ] {
            a.inputs.insert(flag.into(), "true".into());
            a.check_policy().unwrap();
            a.inputs.insert(flag.into(), "not-a-boolean".into());
            assert!(a.check_policy().is_err());
            a.inputs.insert(flag.into(), "false".into());
            a.check_policy().unwrap();
        }
        a.inputs
            .insert("stripe_dk_ingest_restricted_api_key".into(), "true".into());
        assert!(a.check_policy().is_err());
    }

    fn files(a: &mut Approval, config: &str) -> Vec<(PathBuf, String)> {
        [
            ("main.tf", config),
            ("forest/config.json", "{}"),
            (".terraform.lock.hcl", ""),
        ]
        .into_iter()
        .map(|(name, text)| {
            a.files.insert(name.into(), digest(text.as_bytes()));
            (name.into(), text.into())
        })
        .collect()
    }

    const ROOT_CONFIG: &str = r#"
terraform {
  backend "http" {}
}
resource "terraform_data" "example" { input = "must-not-appear" }
output "snapshot" { value = "reviewed" }
"#;

    #[test]
    fn zip_materialization_checks_the_raw_digest_and_never_treats_the_asset_as_hcl() {
        let mut a = approval();
        let name = "data/collector.zip";
        let mut input = files(&mut a, ROOT_CONFIG);
        a.files.insert(name.into(), digest(b"PK\x03\x04\0\xff\r\n"));
        input.push((name.into(), "forest-native-zip-v1:504b030400ff0d0a".into()));
        let dir = tempfile::tempdir().unwrap();
        a.stage(dir.path(), input.clone()).unwrap();
        let path = dir.path().join(name);
        assert_eq!(std::fs::read(&path).unwrap(), b"PK\x03\x04\0\xff\r\n");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(path.metadata().unwrap().permissions().mode() & 0o177, 0);
        }
        let changed = tempfile::tempdir().unwrap();
        input.last_mut().unwrap().1.push_str("00");
        assert!(a.stage(changed.path(), input).is_err());
        assert!(!changed.path().join(name).exists());
    }

    #[test]
    fn only_a_single_empty_http_backend_in_an_approved_active_file_can_be_rebound() {
        let mut a = approval();
        for config in [
            "# terraform { backend \"http\" {} }",
            "terraform {\n backend \"http\" { address = \"https://example.com\" }\n}",
            "terraform {\n backend \"s3\" {}\n}",
            "terraform {\n backend \"http\" {}\n cloud {}\n}",
            "terraform {\n backend \"http\" {}\n backend \"http\" {}\n}",
        ] {
            let root = tempfile::tempdir().unwrap();
            let input = files(&mut a, config);
            assert!(a.stage(root.path(), input).is_err());
        }
        for (name, extra) in [
            ("override.tf", "terraform {\n backend \"local\" {}\n}"),
            ("other.tf.json", "{}"),
            ("other.tofu.json", "{}"),
            ("main.tofu", ""),
            ("terraform.tfstate", "{}"),
        ] {
            let root = tempfile::tempdir().unwrap();
            let mut a = approval();
            let mut input = files(&mut a, ROOT_CONFIG);
            a.files.insert(name.into(), digest(extra.as_bytes()));
            input.push((name.into(), extra.into()));
            assert!(a.stage(root.path(), input).is_err());
        }
        let root = tempfile::tempdir().unwrap();
        let mut input = files(&mut a, ROOT_CONFIG);
        input[0].1.push_str("# unapproved");
        assert!(a.stage(root.path(), input).is_err());
    }

    pub(super) fn report() -> serde_json::Value {
        json!({
            "format_version": "1.2",
            "terraform_version": "1.13.11",
            "timestamp": "2026-12-15T00:00:00Z",
            "configuration": {},
            "planned_values": {},
            "errored": false,
            "resource_changes": [{
                "mode": "managed", "address": "terraform_data.example",
                "change": {"actions": ["create"], "after": "must-not-appear"}
            }]
        })
    }

    #[test]
    fn comparison_covers_unchanged_addresses_and_ordered_replacements_without_returning_values() {
        let mut a = approval();
        a.managed = 2;
        a.inventory_sha256 = digest(b"terraform_data.earlier\nterraform_data.example");
        a.changes.insert(
            "terraform_data.example".into(),
            vec!["delete".into(), "create".into()],
        );
        let mut plan = report();
        plan["resource_changes"][0]["change"]["actions"] = json!(["delete", "create"]);
        plan["resource_changes"]
            .as_array_mut()
            .unwrap()
            .push(json!({
                "mode":"managed", "address":"terraform_data.earlier", "change":{"actions":["no-op"]}
            }));
        let result = a.compare(plan.to_string().as_bytes()).unwrap();
        assert!(!result.contains("must-not-appear"));
        plan["resource_changes"][0]["change"]["actions"] = json!(["create", "delete"]);
        assert!(a.compare(plan.to_string().as_bytes()).is_err());
        plan["resource_changes"][0]["change"]["actions"] = json!(["delete", "create"]);
        for name in ["terraform_data.other", "terraform_data.example"] {
            plan["resource_changes"][1]["address"] = json!(name);
            assert!(a.compare(plan.to_string().as_bytes()).is_err());
        }
    }

    #[test]
    fn only_platform_may_add_the_two_tunnel_outputs_without_changing_resource_actions() {
        let mut a = approval();
        let mut plan = report();
        let outputs = json!({
            "tunnel_auth_host": {"actions": ["create"], "after": "private-host"},
            "tunnel_domain": {"actions": ["create"], "after": "private-domain"},
            "existing": {"actions": ["no-op"]}
        });
        plan["output_changes"] = outputs.clone();
        assert!(a.compare(plan.to_string().as_bytes()).is_err());
        for platform in ["platform-dev", "platform-prod"] {
            a.destination = platform.into();
            let result = a.compare(plan.to_string().as_bytes()).unwrap();
            assert!(!result.contains("private-"));
        }
        for changed_outputs in [
            json!({"tunnel_domain": {"actions": ["create"]}}),
            json!({
                "tunnel_auth_host": {"actions": ["create"]},
                "tunnel_domain": {"actions": ["update"]}
            }),
            json!({
                "tunnel_auth_host": {"actions": ["create"]},
                "tunnel_domain": {"actions": ["create"]},
                "extra": {"actions": ["create"]}
            }),
        ] {
            plan["output_changes"] = changed_outputs;
            assert!(a.compare(plan.to_string().as_bytes()).is_err());
        }
        plan["output_changes"] = outputs;
        plan["resource_changes"][0]["change"]["actions"] = json!(["delete"]);
        assert!(a.compare(plan.to_string().as_bytes()).is_err());
    }

    #[test]
    fn expanded_reader_requires_own_account_and_exact_grants() {
        for (destination, environment, account) in [
            ("finance", "finance", "811822680778"),
            ("platform-dev", "dev", "618060699933"),
            ("platform-prod", "prod", "462774209206"),
            ("core-prod", "prod", "189949407637"),
        ] {
            let mut a = approval();
            a.organisation = "understory".into();
            a.destination = destination.into();
            a.environment = environment.into();
            a.account_id = account.into();
            a.project_id = Uuid::from_u128(17);
            a.inputs.insert("aws_account_id".into(), account.into());
            if destination == "core-prod" {
                a.inputs
                    .insert("ALGOLIA_APP_ID".into(), "public-app".into());
            }
            a.versions = expansion::grants(destination, environment)
                .unwrap()
                .iter()
                .map(|(name, _)| ((*name).into(), 1))
                .collect();
            a.check_policy().unwrap();

            for key in ["linear_agent_oauth_credentials", "incident_io_endpoint"] {
                a.inputs.insert(key.into(), "private-value".into());
                assert!(a.check_policy().is_err());
                a.inputs.remove(key);
            }
            a.account_id = "000000000000".into();
            assert!(a.check_policy().is_err());
            a.account_id = account.into();
            a.environment = "another-environment".into();
            assert!(a.check_policy().is_err());
            a.environment = environment.into();
            a.versions.pop_last();
            assert!(a.check_policy().is_err());
        }
        assert!(reserved("forest-platform-dev-inputs-plan"));
        assert!(reserved("forest-core-prod-inputs-plan"));
    }

    #[test]
    fn missing_failure_status_and_incomplete_or_foreign_plans_fail_closed() {
        let a = approval();
        for (field, value) in [
            ("format_version", json!("1.1")),
            ("terraform_version", json!("1.13.10")),
            ("errored", json!(true)),
            ("complete", json!(false)),
            ("deferred_changes", json!([{}])),
            ("checks", json!([{"status":"fail"}])),
            ("checks", json!([{"status":"unknown"}])),
            ("output_changes", json!({"output":{"actions":["update"]}})),
        ] {
            let mut plan = report();
            plan[field] = value;
            assert!(a.compare(plan.to_string().as_bytes()).is_err());
        }
        let mut plan = report();
        plan["resource_changes"]
            .as_array_mut()
            .unwrap()
            .push(json!({
                "mode":"data", "address":"data.example.pending", "change":{"actions":["read"]}
            }));
        assert!(a.compare(plan.to_string().as_bytes()).is_err());
        let mut plan = report();
        plan.as_object_mut().unwrap().remove("errored");
        assert!(a.compare(plan.to_string().as_bytes()).is_err());
    }

    #[test]
    fn rebinding_leaves_unrelated_hcl_and_embedded_backend_text_untouched() {
        let config = r#"# backend "http" {}
terraform {
  backend "http" {
    # defaults from the caller
  }
  required_version = "1.13.11"
}
locals {
  example = <<-EOT
  backend "http" {}
  EOT
}
"#;
        let mut a = approval();
        let input = files(&mut a, config);
        let dir = tempfile::tempdir().unwrap();
        a.stage(dir.path(), input).unwrap();
        let staged = std::fs::read_to_string(dir.path().join("main.tf")).unwrap();
        assert_eq!(
            staged,
            config.replace(
                "backend \"http\" {\n    # defaults from the caller\n  }",
                "backend \"local\" { path = \"../terraform.tfstate\" }"
            )
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn losing_the_snapshot_or_changing_the_provider_lock_blocks_the_next_command() {
        let work = worker::workspace().unwrap();
        let mut approval = approval();
        let files = files(&mut approval, ROOT_CONFIG);
        approval.stage(&work.path().join("source"), files).unwrap();
        let preview = Preview {
            approval,
            grants: Vec::new(),
            engine: OpenTofu {
                executable: "/usr/bin/tofu".into(),
                identity: "test".into(),
            },
            work,
        };
        assert!(preview.plan().is_err());
        preview.stage_snapshot("dev.example", "reviewed").unwrap();
        std::fs::write(
            preview.work.path().join("source/.terraform.lock.hcl"),
            "# changed",
        )
        .unwrap();
        assert!(preview.plan().is_err());
        assert!(preview.show().is_err());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_matching_plan_cannot_succeed_while_the_private_workspace_is_in_use() {
        let work = worker::workspace().unwrap();
        let preview = Preview {
            approval: approval(),
            grants: Vec::new(),
            engine: OpenTofu {
                executable: "/usr/bin/tofu".into(),
                identity: "test".into(),
            },
            work: Arc::clone(&work),
        };
        let report = report().to_string();
        let error = preview.compare(report.as_bytes()).unwrap_err();
        assert!(error.to_string().contains("workspace still in use"));
        assert!(!error.to_string().contains("must-not-appear"));
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn cancellation_stops_provider_descendants_and_removes_the_workspace() {
        use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};

        let name = concat!(
            module_path!(),
            "::cancellation_stops_provider_descendants_and_removes_the_workspace"
        );
        if !worker::tests::run_subreaper_fixture(name) {
            return;
        }
        let work = worker::workspace().unwrap();
        let dir = work.path().to_owned();
        std::fs::create_dir(dir.join("source")).unwrap();
        worker::private_file(&dir.join("terraform.tfstate"), b"reviewed").unwrap();
        let mut child = work
            .command(Path::new("/bin/sh"))
            .args(["-ec", "sleep 30 & echo $!; wait"])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut out = BufReader::new(child.stdout.take().unwrap());
        let mut ready = String::new();
        out.read_line(&mut ready).await.unwrap();
        let descendant = ready.trim().parse::<i32>().unwrap();
        let task = tokio::spawn(async move {
            let result = child.wait().await;
            drop(work);
            result
        });
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        let eof = tokio::time::timeout(std::time::Duration::from_secs(3), out.read(&mut [0]))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(eof, 0);
        assert!(!dir.try_exists().unwrap());
        worker::tests::reap_adopted_zombie(descendant);
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    #[ignore = "set FOREST_TEST_OPENTOFU to OpenTofu 1.13.11"]
    async fn bootstrap_init_installs_nested_sibling_modules_without_a_network_mirror() {
        let work = worker::workspace().unwrap();
        let source = work.path().join("source");
        for (path, body) in [
            (".terraform.lock.hcl", ""),
            ("main.tf", "module \"outer\" { source = \"./outer\" }"),
            (
                "outer/main.tf",
                "module \"inner\" { source = \"../inner\" }",
            ),
            ("inner/main.tf", "output \"result\" { value = 42 }"),
        ] {
            let file = source.join(path);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, body).unwrap();
        }
        worker::configure_providers(work.path(), Path::new(worker::PROVIDERS)).unwrap();
        super::super::module_mirror::stage_modules(&source, None).unwrap();
        let preview = Preview {
            approval: bootstrap::tests::example("aws"),
            grants: vec![],
            engine: OpenTofu {
                executable: std::env::var_os("FOREST_TEST_OPENTOFU").unwrap().into(),
                identity: "test".into(),
            },
            work,
        };
        assert!(preview.init().status().await.unwrap().success());
        let validation = preview
            .work
            .command(preview.engine.executable())
            .args(["validate", "-json"])
            .output()
            .await
            .unwrap();
        assert!(validation.status.success());
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&validation.stdout).unwrap()["valid"],
            true
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    #[ignore = "set FOREST_TEST_OPENTOFU to OpenTofu 1.13.11"]
    async fn tofu_returns_only_the_matching_baseline_after_removing_the_private_plan() {
        use std::os::{fd::AsRawFd, unix::fs::PermissionsExt};

        let sentinel = super::super::sentinel();
        let fixture = tempfile::tempdir().unwrap();
        let providers = fixture.path().join("providers");
        std::fs::create_dir(&providers).unwrap();
        let real = fixture.path().join("tofu");
        std::os::unix::fs::symlink(std::env::var_os("FOREST_TEST_OPENTOFU").unwrap(), &real)
            .unwrap();
        let wrapper = fixture.path().join("check-fd");
        std::fs::write(
            &wrapper,
            format!(
                r#"#!/bin/sh
set -e
[ ! -e /proc/self/fd/{} ]
[ -z "$FOREST_TEST_OPENTOFU$TF_HTTP_PASSWORD$TF_HTTP_USERNAME$TF_PLUGIN_CACHE_DIR" ]
[ -z "$TF_VAR_stripe_es_admin_api_key" ]
[ "$HOME" = "$(dirname "$PWD")/home" ]
[ "$TMPDIR" = "$(dirname "$PWD")/tmp" ]
if [ "$1" = plan ]; then
    [ "$AWS_ACCESS_KEY_ID:$AWS_SECRET_ACCESS_KEY" = test:sample ]
    [ "$(stat -c %a ../inputs/stripe_es_admin_api_key.tfvars.json)" = 600 ]
else
    [ -z "$AWS_ACCESS_KEY_ID$AWS_SECRET_ACCESS_KEY$TF_VAR_forest_role_arn" ]
    [ ! -e ../inputs/stripe_es_admin_api_key.tfvars.json ]
fi
exec "$(dirname "$0")/tofu" "$@"
"#,
                sentinel.as_raw_fd()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o700)).unwrap();
        let work = worker::workspace().unwrap();
        assert_eq!(
            work.path().metadata().unwrap().permissions().mode() & 0o777,
            0o700
        );
        let mut approval = approval();
        let source = work.path().join("source");
        let config = format!(
            "{ROOT_CONFIG}\nvariable \"stripe_es_admin_api_key\" {{\n type = string\n sensitive = true\n}}\n"
        );
        let input = files(&mut approval, &config);
        approval.stage(&source, input).unwrap();
        worker::configure_providers(work.path(), &providers).unwrap();
        let name = "forest-stripe-es-example-dev-plan";
        approval.versions.insert(name.into(), 2);
        let stripe = Grant {
            organisation: approval.organisation.clone(),
            destination: approval.destination.clone(),
            name: name.into(),
            version: 2,
            input: approval.input(name).unwrap(),
            workspace: Arc::downgrade(&work),
        };
        super::super::module_mirror::stage_modules(&source, None).unwrap();

        // Without this snapshot, the output would be a create, not a no-op.
        let state = json!({
            "version":4, "terraform_version":"1.13.11", "serial":1,
            "lineage":"503d2dfd-83b8-4870-8d0b-a57639576b48",
            "outputs":{"snapshot":{"type":"string","value":"reviewed"}},
            "resources":[]
        })
        .to_string();
        approval.state_sha256 = digest(state.as_bytes());
        let p = Preview {
            approval,
            grants: vec![],
            engine: OpenTofu {
                executable: wrapper,
                identity: "test".into(),
            },
            work,
        };
        let dir = p.work.path().to_owned();
        assert!(p.stage_snapshot("dev.example", "wrong").is_err());
        assert!(p.stage_snapshot("other.example", &state).is_err());
        p.stage_snapshot("dev.example", &state).unwrap();
        assert!(p.stage_snapshot("dev.example", &state).is_err());
        assert!(
            p.init()
                .stderr(Stdio::inherit())
                .status()
                .await
                .unwrap()
                .success()
        );
        let mut plan = p.plan().unwrap();
        let aws = Grant {
            organisation: p.approval.organisation.clone(),
            destination: p.approval.destination.clone(),
            name: "forest-iac-example-dev-plan".into(),
            version: 1,
            input: Input::Aws,
            workspace: Weak::new(),
        };
        aws.inject(
            &mut plan,
            r#"{"access_key_id":"test","secret_access_key":"sample"}"#,
        )
        .unwrap();
        let value = "synthetic-\"input\nmust-not-appear";
        stripe.inject(&mut plan, value).unwrap();
        assert!(stripe.inject(&mut plan, "replacement").is_err());
        assert!(
            !plan
                .as_std()
                .get_args()
                .any(|arg| arg.to_string_lossy().contains(value))
        );
        assert!(
            plan.stderr(Stdio::inherit())
                .status()
                .await
                .unwrap()
                .success()
        );
        drop(plan);
        assert!(dir.join("review.tfplan").is_file());
        let shown = p.show().unwrap().output().await.unwrap();
        assert!(shown.status.success());
        assert_eq!(
            std::fs::read_to_string(dir.join("terraform.tfstate")).unwrap(),
            state
        );
        let output = p.compare(&shown.stdout).unwrap();
        assert!(output.contains("terraform_data.example"));
        assert!(!output.contains("must-not-appear"));
        assert!(!dir.try_exists().unwrap());
        assert!(stripe.inject(&mut Command::new("unused"), value).is_err());
    }
}
