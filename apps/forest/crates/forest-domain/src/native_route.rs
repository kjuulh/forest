//! Native promotion authority comes from the operator, never from an annotation or CUE.
use std::{
    collections::{BTreeMap, HashSet},
    sync::Arc,
};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

pub mod bootstrap;

pub const TERRAFORM: &str = "forest/terraform@1";

/// Verify the actual source bytes, not the text envelope in the staging store.
/// The worker uses the same check with its independently approved inventory.
pub fn verified_bytes<'a>(
    approved: &BTreeMap<String, String>,
    name: &str,
    content: &'a str,
) -> Result<std::borrow::Cow<'a, [u8]>> {
    let bytes = forest_manifest::native_asset::bytes(name, content).map_err(Refused)?;
    expect_file_digest(approved, name, &bytes)?;
    Ok(bytes)
}

pub(crate) fn expect_file_digest(
    approved: &BTreeMap<String, String>,
    name: &str,
    bytes: &[u8],
) -> Result<()> {
    let pin = approved
        .get(name)
        .ok_or(Refused("unapproved deployment file"))?;
    if pin != &format!("{:x}", Sha256::digest(bytes)) {
        return Err(Refused("deployment files differ from approved build"));
    }
    Ok(())
}

#[derive(Debug, thiserror::Error)]
#[error("native_route_mismatch: {0}")]
pub struct Refused(pub &'static str);

type Result<T, E = Refused> = std::result::Result<T, E>;

#[derive(Clone, Default)]
pub struct Catalog(Arc<[Route]>);

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Route {
    pub organisation: String,
    pub project: String,
    pub project_id: Uuid,
    repository: String,
    git_ref: String,
    pub environment: String,
    pub environment_id: Uuid,
    pub destination: String,
    pub destination_id: Uuid,
    pub pipeline_id: Uuid,
    // Absent while enrolled but awaiting an independently verified build.
    approved: Option<Build>,
    // Never accepted from the catalog itself. Filled by the trusted loader
    // after it independently verifies prerequisites for this exact build.
    #[serde(skip)]
    cleared_until: Option<chrono::DateTime<chrono::Utc>>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Build {
    artifact_id: Uuid,
    commit: String,
    files: BTreeMap<String, String>,
    // Omit when absent to preserve the receipt of existing promotion routes.
    #[serde(skip_serializing_if = "Option::is_none")]
    intake_sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    proposal: Option<Box<bootstrap::proposal::Proposal>>,
}

pub fn intake_stage(stages: &Value) -> Option<&str> {
    stages
        .as_object()?
        .iter()
        .find_map(|(id, stage)| stage.get("native_intake").map(|_| id.as_str()))
}

fn exact(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn hex(value: &str, len: usize) -> bool {
    value.len() == len
        && value
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

impl Catalog {
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        let routes: Vec<Route> =
            serde_json::from_slice(bytes).map_err(|_| Refused("invalid operator catalog"))?;
        if routes.is_empty() {
            return Err(Refused("empty operator catalog"));
        }
        for (i, route) in routes.iter().enumerate() {
            route.validate()?;
            if routes[..i].iter().any(|other| route.conflicts(other)) {
                return Err(Refused("ambiguous operator bindings"));
            }
        }
        Ok(Self(routes.into()))
    }

    pub fn load<E: From<Refused>>(
        bytes: &[u8],
        verify: impl Fn(&Route) -> Result<chrono::DateTime<chrono::Utc>, E>,
    ) -> Result<Self, E> {
        let mut catalog = Self::parse(bytes)?;
        for route in Arc::get_mut(&mut catalog.0).expect("freshly parsed catalog") {
            if route.intake().is_some() {
                route.cleared_until = Some(verify(route)?);
            }
        }
        Ok(catalog)
    }

    pub fn enrolled(&self, id: Uuid, org: &str, project: &str) -> bool {
        self.0
            .iter()
            .any(|r| r.project_id == id || (r.organisation == org && r.project == project))
    }

    pub fn reserved(&self, org: &str, id: Uuid, name: &str) -> bool {
        self.0
            .iter()
            .any(|r| r.destination_id == id || (r.organisation == org && r.destination == name))
    }

    pub fn protects_org(&self, org: &str) -> bool {
        self.0.iter().any(|r| r.organisation == org)
    }

    pub fn dispatch_route(&self, job: QueuedTarget<'_>) -> Result<Option<&Route>> {
        let protected = job.receipted
            || self.enrolled(job.project_id, job.organisation, job.project)
            || self.reserved(
                job.organisation,
                job.destination_id,
                job.destination.unwrap_or_default(),
            );
        if !protected {
            return Ok(None);
        }
        let destination = job
            .destination
            .ok_or(Refused("native destination disappeared"))?;
        let route = self
            .0
            .iter()
            .find(|r| r.project_id == job.project_id && r.destination_id == job.destination_id)
            .ok_or(Refused("unbound queued project or destination"))?;
        if !job.receipted
            || !job.active
            || route.destination != destination
            || route.organisation != job.organisation
            || route.environment != job.environment
            || !job.terraform
        {
            return Err(Refused("queued target no longer matches the native route"));
        }
        Ok(Some(route))
    }

    pub fn execution_route(&self, artifact: Uuid, env: &str, receipt: &str) -> Result<&Route> {
        self.0
            .iter()
            .find(|route| {
                route.environment == env
                    && route
                        .approved
                        .as_ref()
                        .is_some_and(|build| build.artifact_id == artifact)
                    && route.receipt() == receipt
            })
            .ok_or(Refused("execution no longer matches the approved build"))
    }

    pub fn select(
        &self,
        id: Uuid,
        environments: &[String],
        destinations: &[String],
        explicit_pipeline: bool,
    ) -> Result<&Route> {
        let [env] = environments else {
            return Err(Refused("select exactly one environment"));
        };
        let route = self
            .0
            .iter()
            .find(|r| r.project_id == id && r.environment == *env)
            .ok_or(Refused("unbound project or environment"))?;
        if !explicit_pipeline || !destinations.is_empty() {
            return Err(Refused(
                "use an explicit pipeline and environment only; no trigger, force or destination",
            ));
        }
        Ok(route)
    }
}

pub struct QueuedTarget<'a> {
    pub project_id: Uuid,
    pub organisation: &'a str,
    pub project: &'a str,
    pub destination_id: Uuid,
    pub destination: Option<&'a str>,
    pub environment: &'a str,
    pub terraform: bool,
    pub active: bool,
    pub receipted: bool,
}

impl Route {
    fn validate(&self) -> Result<()> {
        if ![
            &self.organisation,
            &self.project,
            &self.environment,
            &self.destination,
        ]
        .into_iter()
        .all(|s| exact(s))
            || [
                self.project_id,
                self.environment_id,
                self.destination_id,
                self.pipeline_id,
            ]
            .contains(&Uuid::nil())
        {
            return Err(Refused("expected named, non-nil targets"));
        }
        let repo = self
            .repository
            .strip_prefix("https://github.com/")
            .and_then(|s| s.split_once('/'));
        if !repo.is_some_and(|(owner, name)| exact(owner) && exact(name))
            || !self.git_ref.strip_prefix("refs/heads/").is_some_and(exact)
        {
            return Err(Refused(
                "expected canonical repository and protected branch",
            ));
        }
        if let Some(build) = &self.approved {
            build.validate()?;
            if matches!(self.destination.as_str(), "stripe-dev" | "stripe-prod")
                && (build.intake_sha256.is_none() || build.proposal.is_some())
            {
                return Err(Refused("Stripe routes are terminal intake only"));
            }
            if let Some(proposal) = &build.proposal {
                self.check_plaintext_pilot()?;
                proposal.check_route(self, build.intake_sha256.is_some())?;
            } else if build.intake_sha256.is_some() {
                self.check_plaintext_pilot()?;
            } else if bootstrap::Root::named(&self.destination).is_some()
                || bootstrap::protected_project(self.project_id)
                || matches!(
                    self.project.as_str(),
                    "infrastructure-aws" | "infrastructure-iam-core"
                )
            {
                return Err(Refused("bootstrap routes are intake-only"));
            }
        }
        Ok(())
    }

    // A valid operator route by itself is not a plaintext exception. These
    // names are additional to the catalog's exact live UUID and receipt checks.
    fn check_plaintext_pilot(&self) -> Result<()> {
        let (project, environment, branch) = match self.destination.as_str() {
            "core-dev" => ("infrastructure-core", "dev", "dev"),
            "core-prod" => ("infrastructure-core", "prod", "prod"),
            "data-dev" => ("infrastructure-data", "data-dev", "data-dev"),
            "data-prod" => ("infrastructure-data", "data", "data"),
            "platform-dev" => ("infrastructure-platform", "dev", "dev"),
            "platform-prod" => ("infrastructure-platform", "prod", "prod"),
            "finance" => ("infrastructure-finance", "finance", "main"),
            "stripe-dev" => ("infrastructure-stripe", "stripe-dev", "dev"),
            "stripe-prod" => ("infrastructure-stripe", "stripe-prod", "prod"),
            "aws" => ("infrastructure-aws", "aws", "main"),
            "iam-core" => ("infrastructure-iam-core", "iam-core", "main"),
            _ => return Err(Refused("not a plaintext pilot destination")),
        };
        if self.organisation != "understory"
            || self.project != project
            || self.environment != environment
            || self
                .repository
                .strip_prefix("https://github.com/understory-io/")
                != Some(project)
            || self.git_ref.strip_prefix("refs/heads/") != Some(branch)
        {
            return Err(Refused("not a plaintext pilot binding"));
        }
        Ok(())
    }

    fn conflicts(&self, other: &Self) -> bool {
        self.destination_id == other.destination_id
            || self.pipeline_id == other.pipeline_id
            || (&self.organisation, &self.destination) == (&other.organisation, &other.destination)
            || (&self.repository, &self.git_ref) == (&other.repository, &other.git_ref)
            || self
                .approved
                .as_ref()
                .zip(other.approved.as_ref())
                .is_some_and(|(a, b)| a.artifact_id == b.artifact_id)
            || self.project_conflicts(other)
    }

    fn project_conflicts(&self, other: &Self) -> bool {
        let same_name = self.organisation == other.organisation && self.project == other.project;
        if same_name != (self.project_id == other.project_id) {
            return true;
        }
        same_name
            && (self.repository != other.repository
                || self.environment == other.environment
                || self.environment_id == other.environment_id)
    }

    pub fn verify_source(&self, artifact: Uuid, reference: &Value, items: &Value) -> Result<()> {
        let build = self
            .approved
            .as_ref()
            .ok_or(Refused("no approved source"))?;
        if artifact != build.artifact_id
            || reference["repo_url"] != self.repository
            || reference["commit_branch"].as_str() != self.git_ref.strip_prefix("refs/heads/")
            || reference["commit_sha"] != build.commit
        {
            return Err(Refused(
                "repository, protected ref, commit or artifact differs from approved source",
            ));
        }
        let Some([item]) = items.as_array().map(Vec::as_slice) else {
            return Err(Refused("expected one deployment"));
        };
        if item["env"] != self.environment
            || item["destination"] != format!("^{}$", self.destination)
            || item["destination_type"] != TERRAFORM
            || !item["config"].is_null()
        {
            return Err(Refused(
                "expected one exact native deployment without overrides",
            ));
        }
        Ok(())
    }

    pub fn verify_files<'a>(
        &self,
        files: impl Iterator<Item = (&'a str, &'a str, &'a str, &'a str)>,
    ) -> Result<()> {
        let approved = &self
            .approved
            .as_ref()
            .ok_or(Refused("no approved source"))?
            .files;
        let selector = format!("^{}$", self.destination);
        let root = format!("{}/{selector}/{TERRAFORM}/", self.environment);
        let mut seen = HashSet::new();
        for (path, env, dest, content) in files {
            let name = path
                .strip_prefix(&root)
                .ok_or(Refused("unexpected deployment root"))?;
            if env != self.environment
                || dest != selector
                || !seen.insert(name)
                || (name.ends_with(".zip")
                    && forest_manifest::native_asset::deployment_zip(path) != Some(name))
            {
                return Err(Refused("deployment files differ from approved build"));
            }
            verified_bytes(approved, name, content)?;
        }
        if seen.len() != approved.len() {
            return Err(Refused("incomplete deployment"));
        }
        Ok(())
    }

    pub fn approved_artifact(&self) -> Option<Uuid> {
        self.approved.as_ref().map(|build| build.artifact_id)
    }

    pub fn intake_clearance(
        &self,
        now: chrono::DateTime<chrono::Utc>,
    ) -> Result<chrono::DateTime<chrono::Utc>> {
        self.cleared_until
            .filter(|until| *until > now)
            .ok_or(Refused("missing or expired independent intake clearance"))
    }

    pub fn proposal(&self) -> Option<&bootstrap::proposal::Proposal> {
        self.approved.as_ref()?.proposal.as_deref()
    }

    pub fn proposal_files(&self) -> Result<&BTreeMap<String, String>> {
        self.approved
            .as_ref()
            .filter(|build| build.proposal.is_some())
            .map(|build| &build.files)
            .ok_or(Refused("no approved proposal files"))
    }

    pub fn intake(&self) -> Option<(&str, &str)> {
        let build = self.approved.as_ref()?;
        Some((&build.commit, build.intake_sha256.as_deref()?))
    }

    /// Canonical StageDefinition serialization. Keep the receipt on the frozen plan,
    /// not in the mutable stage states. The coordinator ignores unknown fields.
    pub fn snapshot(&self, stages: &Value) -> Result<Value> {
        let plan = format!("plan-{}", self.destination);
        let deploy = format!("deploy-{}", self.destination);
        let mut expected = json!({
            (plan.clone()): {"type":"plan","environment":self.environment,"auto_approve":false,"destroy":false,"depends_on":[]}
        });
        if self.intake().is_none() {
            expected[deploy] =
                json!({"type":"deploy","environment":self.environment,"depends_on":[plan]});
        }
        if stages != &expected {
            return Err(Refused(
                "pipeline does not match the reviewed native purpose",
            ));
        }
        if let Some(build) = &self.approved
            && let Some(digest) = &build.intake_sha256
        {
            expected[&plan]["native_intake"] = json!(digest);
            expected[&plan]["native_files"] = json!(build.files);
        }
        if let Some(proposal) = self.proposal() {
            expected[&plan]["native_proposal"] = json!(proposal.parity_sha256);
        }
        expected[plan]["native_receipt"] = Value::String(self.receipt());
        Ok(expected)
    }

    fn receipt(&self) -> String {
        let digest = Sha256::digest(serde_json::to_vec(self).expect("route serializes"));
        format!("{digest:x}")
    }

    pub fn check_dispatch(
        &self,
        mode: &str,
        stage: Option<&str>,
        states: &Value,
        release: Uuid,
    ) -> Result<()> {
        let id = format!("{mode}-{}", self.destination);
        if !matches!(mode, "plan" | "deploy")
            || stage != Some(&id)
            || states[&id]["status"] != "ACTIVE"
            || states[&id]["release_ids"] != json!([release])
        {
            return Err(Refused("queued release is not the active native stage"));
        }
        let plan = &states[format!("plan-{}", self.destination)];
        if self.intake().is_some() && (mode != "plan" || !plan["approval_status"].is_null()) {
            return Err(Refused(
                "intake is a terminal plan, never an approval or deploy",
            ));
        }
        if self.proposal().is_some() {
            bootstrap::proposal::manual_approval(mode, plan)?;
        }
        if mode == "deploy"
            && (plan["approval_status"] != "APPROVED" || plan["status"] != "SUCCEEDED")
        {
            return Err(Refused("native deploy requires its approved plan"));
        }
        Ok(())
    }
}

impl Build {
    fn validate(&self) -> Result<()> {
        if self.artifact_id.is_nil()
            || !hex(&self.commit, 40)
            || self.intake_sha256.as_ref().is_some_and(|pin| !hex(pin, 64))
            || !self.files.contains_key(".terraform.lock.hcl")
            || !self.files.contains_key("forest/config.json")
        {
            return Err(Refused(
                "expected artifact ID, full commit, provider lock and deployment record",
            ));
        }
        for (name, digest) in &self.files {
            if !hex(digest, 64)
                || (name.ends_with(".zip") && !forest_manifest::native_asset::zip_path(name))
                || name.contains('\\')
                || name.split('/').any(|p| matches!(p, "" | "." | ".."))
            {
                return Err(Refused(
                    "expected relative deployment paths and SHA-256 digests",
                ));
            }
        }
        Ok(())
    }
}
