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

pub const KEY: &str = "forest_native_preview";
pub use activation::check_activation;

pub fn reserved(name: &str) -> bool {
    [
        "forest-iac-",
        "forest-cloudflare-",
        "forest-stripe-es-",
        "forest-stripe-dk-",
        "forest-linear-agents-",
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
    account_id: String,
    inputs: HashMap<String, String>,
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
    workspace: Weak<sandbox::Workspace>,
}

#[derive(Clone, Copy)]
enum Input {
    Aws,
    Cloudflare,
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
            Input::Stripe(variable) => {
                // A grant can outlive the preview for settlement checks. Never
                // retain the volume or write through a reused descriptor.
                let workspace = self
                    .workspace
                    .upgrade()
                    .context("preview workspace closed")?;
                let file = format!("{variable}.tfvars.json");
                sandbox::private_file(
                    &workspace.path().join("inputs").join(&file),
                    &serde_json::to_vec(&BTreeMap::from([(variable, value)]))?,
                )?;
                command.arg(format!("-var-file=/inputs/{file}"));
            }
        }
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

    fn check_policy(&self) -> anyhow::Result<()> {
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
                    | "aws_access_key_id"
                    | "aws_secret_access_key"
                    | "aws_session_token"
                    | "aws_profile"
            ) && public_input(k, v)),
            "unapproved native preview input"
        );
        ensure!(
            self.managed > 0
                && self.account_id.len() == 12
                && self.account_id.bytes().all(|b| b.is_ascii_digit())
                && self.inputs.get("aws_account_id") == Some(&self.account_id),
            "native preview account or inventory mismatch"
        );
        ensure!(
            self.versions
                .contains_key(&format!("forest-iac-{}-plan", self.destination))
                && self
                    .versions
                    .iter()
                    .all(|(name, version)| *version > 0 && self.input(name).is_some()),
            "missing or invalid reader grant"
        );
        Ok(())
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
mod inventory;
mod sandbox;

use sandbox::Phase;

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

pub struct Preview {
    approval: Approval,
    pub grants: Vec<Grant>,
    engine: OpenTofu,
    work: Arc<sandbox::Workspace>,
    providers: PathBuf,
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
            sandbox::check_worker()?;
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
            let work = sandbox::workspace()?;
            approval.stage(&work.path().join("source"), files)?;
            ensure!(chrono::Utc::now() < expiry, "preview clearance expired");
            super::module_mirror::stage_modules(&work.path().join("source"), mirror.as_ref())?;
            ensure!(chrono::Utc::now() < expiry, "preview clearance expired");
            for grant in &mut grants {
                if matches!(grant.input, Input::Stripe(_)) {
                    grant.workspace = Arc::downgrade(&work);
                }
            }
            Ok((
                Self {
                    approval,
                    grants,
                    engine,
                    work,
                    providers: PathBuf::from("/usr/local/share/forest/providers"),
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
        sandbox::private_file(
            &self.work.path().join("terraform.tfstate"),
            state.as_bytes(),
        )
    }

    pub fn init(&self) -> Command {
        let mut cmd = self.command(Phase::Init);
        cmd.args([
            "--",
            "/tofu",
            "init",
            "-input=false",
            "-lock=false",
            "-lockfile=readonly",
        ]);
        // Only a cleared #476 exception may run the offline mirror installer.
        if self.approval.modules.is_none() {
            cmd.arg("-get=false");
        }
        cmd
    }

    pub fn plan(&self) -> Command {
        let mut cmd = self.command(Phase::Plan);
        for (name, value) in &self.approval.inputs {
            cmd.env(format!("TF_VAR_{name}"), value);
        }
        cmd.env("TF_VAR_forest_role_arn", self.approval.role_arn());
        cmd.args([
            "--",
            "/tofu",
            "plan",
            "-input=false",
            "-refresh=true",
            "-lock=false",
            "-out=/memory/review.tfplan",
        ]);
        cmd
    }

    /// Inspection is a separate child: the server must fence it just like plan.
    pub fn show(&self) -> Command {
        let mut cmd = self.command(Phase::Show);
        cmd.args(["--", "/tofu", "show", "-json", "/memory/review.tfplan"])
            .stdout(Stdio::piped());
        cmd
    }

    pub fn compare(&self, output: &[u8]) -> anyhow::Result<String> {
        self.approval.compare(output)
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
            state_version: 1,
            reader_review_sha256: digest(b"reviewed"),
            inventory_sha256: digest(b"terraform_data.example"),
            state_id: "dev.example".into(),
            state_sha256: digest(b"reviewed"),
            inputs: HashMap::from([("aws_account_id".into(), "123456789012".into())]),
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

    fn report() -> serde_json::Value {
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
                "backend \"local\" { path = \"/memory/terraform.tfstate\" }"
            )
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    #[ignore = "requires Linux bubblewrap and unprivileged user namespaces"]
    async fn cancellation_removes_the_entire_workspace_including_staged_state() {
        let work = sandbox::workspace().unwrap();
        let dir = work.path().to_owned();
        let (ready, staged) = tokio::sync::oneshot::channel();
        let task = tokio::spawn(async move {
            sandbox::private_file(&work.path().join("terraform.tfstate"), b"reviewed").unwrap();
            ready.send(()).unwrap();
            std::future::pending::<()>().await;
        });
        staged.await.unwrap();
        assert!(dir.join("terraform.tfstate").is_file());
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        assert!(!dir.exists());
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    #[ignore = "requires Linux bubblewrap and FOREST_TEST_OPENTOFU pointing at OpenTofu 1.13.11"]
    async fn isolated_tofu_returns_only_the_matching_baseline_and_drops_the_private_plan() {
        use std::os::{fd::AsRawFd, unix::fs::PermissionsExt};

        // Observe the descriptor table immediately before the real init, plan
        // and show. Expose only the executable, not its host directory.
        let sentinel = super::super::sentinel();
        let fixture = tempfile::tempdir().unwrap();
        let providers = fixture.path().join("providers");
        std::fs::create_dir(&providers).unwrap();
        let tofu = std::env::var_os("FOREST_TEST_OPENTOFU").unwrap();
        let real = providers.join("tofu");
        if std::fs::hard_link(std::fs::canonicalize(&tofu).unwrap(), &real).is_err() {
            std::fs::copy(tofu, &real).unwrap();
        }
        let wrapper = fixture.path().join("check-fd");
        std::fs::write(
            &wrapper,
            format!(
                r#"#!/bin/sh
set -e
[ ! -e /proc/self/fd/{} ]
[ -z "$TF_VAR_stripe_es_admin_api_key" ]
if [ "$1" = plan ]; then
    [ -r /inputs/stripe_es_admin_api_key.tfvars.json ]
    [ ! -w /inputs/stripe_es_admin_api_key.tfvars.json ]
else
    [ ! -e /inputs ]
fi
exec /providers/tofu "$@"
"#,
                sentinel.as_raw_fd()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o700)).unwrap();
        let work = sandbox::workspace().unwrap();
        let mut approval = approval();
        let source = work.path().join("source");
        let config = format!(
            "{ROOT_CONFIG}\nvariable \"stripe_es_admin_api_key\" {{\n type = string\n sensitive = true\n}}\n"
        );
        let input = files(&mut approval, &config);
        approval.stage(&source, input).unwrap();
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
            providers,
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
        let mut plan = p.plan();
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
        let shown = p.show().output().await.unwrap();
        assert!(shown.status.success());
        let output = p.compare(&shown.stdout).unwrap();
        assert!(output.contains("terraform_data.example"));
        assert!(!output.contains("must-not-appear"));
        assert_eq!(
            std::fs::read_to_string(dir.join("terraform.tfstate")).unwrap(),
            state
        );
        drop(p);
        assert!(!dir.exists());
        assert!(stripe.inject(&mut Command::new("unused"), value).is_err());
    }
}
