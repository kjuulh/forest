use std::{collections::BTreeMap, path::Path};

use anyhow::{Context, ensure};
use chrono::{DateTime, TimeDelta, Utc};
use forest_domain::native_route::Route;
use serde::Deserialize;
use uuid::Uuid;

use super::{Approval, Input, digest, worker};

const ROOT: &str = "/usr/local/share/forest";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Clearance {
    approval_sha256: String,
    reader_review_sha256: String,
    versions: BTreeMap<String, i64>,
    issued_at: String,
    expires_at: String,
    offline_mirror_exception: Option<OfflineException>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OfflineException {
    decision: String,
    artifact: Uuid,
    git_sha: String,
    reason: String,
    expires_at: String,
}

// A separately produced assessment of effective permissions, not a lookup of
// live vendor policies. Its exact bytes are pinned by both other documents.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Evidence {
    organisation: String,
    project_id: Uuid,
    destination_id: Uuid,
    destination: String,
    environment: String,
    artifact: Uuid,
    git_sha: String,
    versions: BTreeMap<String, i64>,
    reviewer: String,
    reviewed_at: String,
    expires_at: String,
    #[serde(default)]
    bootstrap_assume_only: String,
    bootstrap_assume_only_by_account: Option<super::bootstrap::Roles>,
    recovered_state_sha256: Option<String>,
    recovered_state_version: Option<i64>,
    role_permissions: String,
    vendor_permissions: BTreeMap<String, String>,
}

fn timestamp(s: &str) -> anyhow::Result<DateTime<Utc>> {
    Ok(DateTime::parse_from_rfc3339(s)?.with_timezone(&Utc))
}

fn window(
    start: &str,
    end: &str,
    now: DateTime<Utc>,
) -> anyhow::Result<(DateTime<Utc>, DateTime<Utc>)> {
    let (start, end) = (timestamp(start)?, timestamp(end)?);
    ensure!(
        start <= now && now < end && end - start <= TimeDelta::hours(24),
        "inactive or unbounded preview authorization"
    );
    Ok((start, end))
}

impl Evidence {
    fn covers_target(&self, approval: &Approval) -> bool {
        if let Some(roles) = &approval.plan_role_arns {
            self.bootstrap_assume_only.is_empty()
                && self.bootstrap_assume_only_by_account.as_ref() == Some(roles)
                && forest_domain::native_route::bootstrap::recovered(
                    approval.state_version,
                    &approval.state_sha256,
                    self.recovered_state_version,
                    self.recovered_state_sha256.as_deref(),
                )
        } else {
            self.bootstrap_assume_only_by_account.is_none()
                && self.recovered_state_sha256.is_none()
                && self.recovered_state_version.is_none()
                && self.bootstrap_assume_only == approval.role_arn()
        }
    }

    fn verify(&self, approval: &Approval) -> anyhow::Result<()> {
        ensure!(
            !self.reviewer.trim().is_empty()
                && self.organisation == approval.organisation
                && self.project_id == approval.project_id
                && self.destination_id == approval.destination_id
                && self.destination == approval.destination
                && self.environment == approval.environment
                && self.artifact == approval.artifact
                && self.git_sha == approval.git_sha
                && self.versions == approval.versions,
            "reader evidence does not cover this build and these grants"
        );
        if let Some(mode) = super::stripe::Mode::for_destination(&approval.destination) {
            ensure!(
                self.bootstrap_assume_only.is_empty()
                    && self.bootstrap_assume_only_by_account.is_none()
                    && self.role_permissions == "not-applicable"
                    && forest_domain::native_route::bootstrap::recovered(
                        approval.state_version,
                        &approval.state_sha256,
                        self.recovered_state_version,
                        self.recovered_state_sha256.as_deref(),
                    )
                    && self.vendor_permissions.len() == self.versions.len()
                    && self.vendor_permissions.iter().all(|(name, permissions)| {
                        self.versions.contains_key(name)
                            && permissions == mode.reviewed_permissions()
                    }),
                "Stripe preview requires independent grant and snapshot recovery evidence"
            );
            return Ok(());
        }
        // Other native routes require one AWS pair. Every non-AWS grant must
        // have its own assessment, including any application input.
        ensure!(
            self.covers_target(approval)
                && self.role_permissions == "read-only"
                && self.vendor_permissions.len() + 1 == self.versions.len()
                && self.vendor_permissions.iter().all(|(name, permissions)| {
                    self.versions.contains_key(name)
                        && match approval.input(name) {
                            // Only the exact Core vendor grants may use independently reviewed write-capable credentials.
                            Some(Input::Vercel | Input::Algolia) => {
                                permissions == "write-capable-accepted"
                            }
                            Some(
                                Input::Cloudflare
                                | Input::Stripe(_)
                                | Input::CoreInputs
                                | Input::PlatformInputs,
                            ) => permissions == "read-only",
                            Some(Input::Aws) | None => false,
                        }
                }),
            "reader evidence does not establish restricted effective permissions"
        );
        Ok(())
    }
}

impl Clearance {
    fn verify(
        &self,
        approval: &Approval,
        policy: &str,
        review: &[u8],
        now: DateTime<Utc>,
    ) -> anyhow::Result<DateTime<Utc>> {
        ensure!(
            self.approval_sha256 == policy
                && self.reader_review_sha256 == approval.reader_review_sha256
                && self.versions == approval.versions
                && digest(review) == self.reader_review_sha256,
            "preview clearance or reader evidence changed"
        );
        let evidence: Evidence =
            serde_json::from_slice(review).context("invalid reader evidence")?;
        evidence.verify(approval)?;
        let (reviewed, review_end) = window(&evidence.reviewed_at, &evidence.expires_at, now)?;
        let (issued, end) = window(&self.issued_at, &self.expires_at, now)?;
        ensure!(issued >= reviewed, "clearance predates reader evidence");
        let mut expiry = end.min(review_end);
        match (&approval.modules, &self.offline_mirror_exception) {
            (None, None) => {}
            (Some(_), Some(exception)) => {
                let until = timestamp(&exception.expires_at)?;
                ensure!(
                    exception.decision == "#476"
                        && exception.artifact == approval.artifact
                        && exception.git_sha == approval.git_sha
                        && !exception.reason.trim().is_empty()
                        && now < until
                        && until <= end,
                    "invalid or expired offline module exception"
                );
                expiry = expiry.min(until);
            }
            _ => anyhow::bail!("offline module use requires an exact #476 exception"),
        }
        Ok(expiry)
    }
}

pub(super) fn load(destination: Uuid, policy: &str) -> anyhow::Result<(Approval, DateTime<Utc>)> {
    let read = |dir: &str| {
        worker::operator_file(
            &Path::new(ROOT)
                .join(dir)
                .join(format!("{destination}.json")),
        )
    };
    let approval = read("previews").context("missing operator preview approval")?;
    let clearance = read("clearances").context("missing operator preview clearance")?;
    let review = read("reader-reviews").context("missing independent reader evidence")?;
    authorize(
        destination,
        policy,
        &approval,
        &clearance,
        &review,
        Utc::now(),
    )
}

fn authorize(
    destination: Uuid,
    policy: &str,
    approval: &[u8],
    clearance: &[u8],
    review: &[u8],
    now: DateTime<Utc>,
) -> anyhow::Result<(Approval, DateTime<Utc>)> {
    // The outermost document pins both inputs. Pinning only the approval
    // would let another worker substitute a different valid time window.
    ensure!(
        digest(clearance) == policy,
        "native preview clearance changed"
    );
    let approval_hash = digest(approval);
    let approval: Approval =
        serde_json::from_slice(approval).context("invalid operator preview approval")?;
    ensure!(
        approval.destination_id == destination,
        "preview destination mismatch"
    );
    approval.check_policy()?;
    let clearance: Clearance =
        serde_json::from_slice(clearance).context("invalid operator preview clearance")?;
    let expires = clearance.verify(&approval, &approval_hash, review, now)?;
    Ok((approval, expires))
}

/// Earliest exclusive expiry of the immutable authorities for this intake.
pub fn check_activation(route: &Route) -> anyhow::Result<DateTime<Utc>> {
    let (commit, policy) = route.intake().context("missing preview intake purpose")?;
    let (approval, expires) = load(route.destination_id, policy)?;
    check_binding(route, commit, &approval)?;
    Ok(expires)
}

fn check_binding(route: &Route, commit: &str, approval: &Approval) -> anyhow::Result<()> {
    ensure!(
        approval.organisation == route.organisation
            && approval.project_id == route.project_id
            && approval.destination == route.destination
            && approval.environment == route.environment
            && Some(approval.artifact) == route.approved_artifact()
            && approval.git_sha == commit,
        "preview clearance does not cover this route"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use forest_domain::native_route::Catalog;
    use serde_json::{Value, json};

    const NOW: &str = "2026-12-15T12:00:00Z";
    const END: &str = "2026-12-15T14:00:00Z";
    const VENDOR: &str = "forest-stripe-es-data-dev-plan";

    struct Documents {
        approval: Approval,
        evidence: Value,
        clearance: Value,
    }

    impl Documents {
        fn new() -> Self {
            let mut approval = super::super::tests::approval();
            approval.organisation = "understory".into();
            approval.project_id = Uuid::from_u128(10);
            approval.destination = "data-dev".into();
            approval.environment = "data-dev".into();
            approval.versions =
                BTreeMap::from([("forest-iac-data-dev-plan".into(), 3), (VENDOR.into(), 7)]);
            approval.files = BTreeMap::from([
                (".terraform.lock.hcl".into(), digest(b"")),
                ("forest/config.json".into(), digest(b"{}")),
                (
                    "main.tf".into(),
                    digest(b"terraform {\n backend \"http\" {}\n}"),
                ),
            ]);
            let evidence = json!({
                "organisation": approval.organisation, "project_id": approval.project_id,
                "destination": approval.destination, "destination_id": approval.destination_id,
                "environment": approval.environment, "artifact": approval.artifact,
                "git_sha": approval.git_sha, "versions": approval.versions,
                "reviewer": "independent-reviewer", "reviewed_at": "2026-12-15T10:00:00Z",
                "expires_at": END,
                "bootstrap_assume_only": "arn:aws:iam::123456789012:role/ForestNativeDataDevPlan",
                "role_permissions": "read-only", "vendor_permissions": {(VENDOR): "read-only"},
            });
            let clearance = json!({
                "versions": approval.versions, "issued_at": "2026-12-15T11:00:00Z",
                "expires_at": "2026-12-15T16:00:00Z"
            });
            let mut docs = Self {
                approval,
                evidence,
                clearance,
            };
            docs.pin();
            docs
        }

        fn pin(&mut self) {
            self.approval.reader_review_sha256 =
                digest(&serde_json::to_vec(&self.evidence).unwrap());
            self.clearance["reader_review_sha256"] = json!(self.approval.reader_review_sha256);
            self.clearance["approval_sha256"] =
                json!(digest(&serde_json::to_vec(&self.approval).unwrap()));
        }

        fn check(&self) -> anyhow::Result<DateTime<Utc>> {
            self.check_worker(&self.clearance)
        }

        fn check_worker(&self, worker: &Value) -> anyhow::Result<DateTime<Utc>> {
            let approval = serde_json::to_vec(&self.approval)?;
            let catalog = Catalog::parse(&serde_json::to_vec(&json!([{
                "organisation": "understory", "project": "infrastructure-data",
                "project_id": self.approval.project_id, "pipeline_id": Uuid::from_u128(11),
                "repository": "https://github.com/understory-io/infrastructure-data",
                "git_ref": "refs/heads/data-dev", "destination": "data-dev",
                "destination_id": self.approval.destination_id, "environment": "data-dev",
                "environment_id": Uuid::from_u128(12),
                "approved": {"artifact_id": self.approval.artifact, "commit": self.approval.git_sha,
                    "files": self.approval.files, "intake_sha256": digest(&serde_json::to_vec(&self.clearance)?)}
            }]))?)
            .unwrap();
            let route = catalog
                .select(self.approval.project_id, &["data-dev".into()], &[], true)
                .unwrap();
            let (commit, policy) = route.intake().unwrap();
            let (approval, expiry) = authorize(
                route.destination_id,
                policy,
                &approval,
                &serde_json::to_vec(worker)?,
                &serde_json::to_vec(&self.evidence)?,
                timestamp(NOW)?,
            )?;
            check_binding(route, commit, &approval)?;
            Ok(expiry)
        }
    }

    #[test]
    fn ordinary_approval_cannot_open_the_mirror_without_a_live_build_specific_exception() {
        let mut docs = Documents::new();
        docs.approval.modules = Some(json!([{
            "project_id": docs.approval.project_id, "environment": "data-dev",
            "repository": "example/modules",
            "pins": [{"tag":"v1", "subdirectory":"widget", "commit":"b".repeat(40)}]
        }]));
        docs.pin();
        assert!(docs.check().is_err());
        docs.clearance["offline_mirror_exception"] = json!({
            "decision": "#476", "artifact": docs.approval.artifact,
            "git_sha": docs.approval.git_sha, "reason": "one offline build",
            "expires_at": "2026-12-15T12:30:00Z",
        });
        assert_eq!(
            docs.check().unwrap(),
            timestamp("2026-12-15T12:30:00Z").unwrap()
        );
        for (field, bad) in [
            ("decision", json!("permanent")),
            ("reason", json!("")),
            ("artifact", json!(Uuid::from_u128(99))),
            ("git_sha", json!("a".repeat(40))),
            ("expires_at", json!(NOW)),
            ("expires_at", json!("2027-01-01T00:00:00Z")),
        ] {
            let old = docs.clearance["offline_mirror_exception"][field].take();
            docs.clearance["offline_mirror_exception"][field] = bad;
            assert!(docs.check().is_err(), "{field}");
            docs.clearance["offline_mirror_exception"][field] = old;
        }
    }

    #[test]
    fn the_same_approval_cannot_swap_clearances_between_workers() {
        let mut docs = Documents::new();
        let original = docs.clearance.clone();
        assert_eq!(docs.check().unwrap(), timestamp(END).unwrap());
        docs.clearance["expires_at"] = json!("2026-12-15T12:15:00Z");
        assert_eq!(
            docs.check().unwrap(),
            timestamp("2026-12-15T12:15:00Z").unwrap()
        );
        assert!(docs.check_worker(&original).is_err());
        let shorter = std::mem::replace(&mut docs.clearance, original);
        assert!(docs.check_worker(&shorter).is_err());
    }

    #[test]
    fn valid_intake_needs_a_separate_clearance_and_exact_unexpired_evidence() {
        let mut docs = Documents::new();
        assert_eq!(docs.check().unwrap(), timestamp(END).unwrap());
        let clearance = docs.clearance.take();
        assert!(docs.check().is_err());
        docs.clearance = clearance;
        let evidence = docs.evidence.take();
        assert!(docs.check().is_err());
        docs.evidence = evidence;
        docs.evidence["reviewer"] = json!("altered");
        assert!(docs.check().is_err());
        docs.pin();
        docs.clearance["versions"][VENDOR] = json!(8);
        assert!(docs.check().is_err());
        docs.clearance["versions"][VENDOR] = json!(7);
        docs.approval.state_version += 1;
        assert!(docs.check().is_err());
        docs.pin();
        docs.clearance["expires_at"] = json!(NOW);
        assert!(docs.check().is_err());
        docs.clearance["expires_at"] = json!("2027-01-01T00:00:00Z");
        assert!(docs.check().is_err());
    }

    #[test]
    fn only_core_vendor_plan_versions_may_attest_the_write_risk() {
        let mut docs = Documents::new();
        docs.approval.destination = "core-dev".into();
        docs.approval.environment = "dev".into();
        docs.approval.account_id = "115578597962".into();
        docs.approval
            .inputs
            .insert("aws_account_id".into(), docs.approval.account_id.clone());
        docs.approval
            .inputs
            .insert("ALGOLIA_APP_ID".into(), "app".into());
        let vercel = "forest-vercel-core-dev-plan";
        let algolia = "forest-algolia-core-dev-plan";
        let vars = "forest-core-dev-inputs-plan";
        docs.approval.versions = ["forest-iac-core-dev-plan", vercel, algolia, vars]
            .into_iter()
            .map(|name| (name.into(), 1))
            .collect();
        docs.evidence["versions"] = json!(docs.approval.versions);
        docs.evidence["destination"] = json!("core-dev");
        docs.evidence["environment"] = json!("dev");
        docs.evidence["bootstrap_assume_only"] = json!(docs.approval.role_arn());
        docs.evidence["vendor_permissions"] = json!({
            (vercel):"write-capable-accepted", (algolia):"write-capable-accepted", (vars):"read-only"
        });
        docs.approval.check_policy().unwrap();
        let mut evidence: Evidence = serde_json::from_value(docs.evidence).unwrap();
        evidence.verify(&docs.approval).unwrap();
        for (key, wrong) in [
            (vercel, "read-only"),
            (algolia, "read-only"),
            (vars, "write-capable-accepted"),
        ] {
            let prior = evidence
                .vendor_permissions
                .insert(key.into(), wrong.into())
                .unwrap();
            assert!(evidence.verify(&docs.approval).is_err());
            evidence.vendor_permissions.insert(key.into(), prior);
        }
    }

    #[test]
    fn bootstrap_review_must_match_the_recovered_head_and_each_plan_role() {
        for root in ["aws", "iam-core"] {
            let a = super::super::bootstrap::tests::example(root);
            let mut review = Documents::new().evidence;
            review
                .as_object_mut()
                .unwrap()
                .remove("bootstrap_assume_only");
            review["project_id"] = json!(a.project_id);
            review["destination"] = json!(a.destination);
            review["environment"] = json!(a.environment);
            review["versions"] = json!(a.versions);
            review["vendor_permissions"] = json!({});
            review["bootstrap_assume_only_by_account"] = json!(a.plan_role_arns);
            review["recovered_state_version"] = json!(a.state_version);
            review["recovered_state_sha256"] = json!(a.state_sha256);
            let verify = |r| serde_json::from_value::<Evidence>(r).unwrap().verify(&a);
            verify(review.clone()).unwrap();
            for (field, wrong) in [
                ("recovered_state_version", json!(a.state_version + 1)),
                ("recovered_state_sha256", json!(digest(b"prior snapshot"))),
                (
                    "bootstrap_assume_only",
                    json!("arn:aws:iam::115578597962:role/Other"),
                ),
                ("bootstrap_assume_only_by_account", Value::Null),
                ("versions", json!({format!("forest-iac-{root}-plan"): 2})),
            ] {
                let mut stale = review.clone();
                stale[field] = wrong;
                assert!(verify(stale).is_err(), "{field}");
            }
            review["bootstrap_assume_only_by_account"]["115578597962"] =
                json!("arn:aws:iam::115578597962:role/Other");
            assert!(verify(review).is_err());
        }
    }

    #[test]
    fn repinning_cannot_authorize_stale_broad_or_unrelated_reader_privileges() {
        for (field, bad) in [
            ("expires_at", json!(NOW)),
            ("reviewed_at", json!("2026-12-14T09:00:00Z")),
            ("reviewed_at", json!("2026-12-15T11:30:00Z")),
            ("destination_id", json!(Uuid::nil())),
            ("project_id", json!(Uuid::nil())),
            ("artifact", json!(Uuid::from_u128(99))),
            (
                "bootstrap_assume_only",
                json!("arn:aws:iam::123456789012:role/Admin"),
            ),
            ("role_permissions", json!("writer")),
            ("vendor_permissions", json!({})),
            ("vendor_permissions", json!({(VENDOR): "writer"})),
            (
                "vendor_permissions",
                json!({(VENDOR): "write-capable-accepted"}),
            ),
            (
                "versions",
                json!({"forest-iac-data-dev-plan":3, (VENDOR):8}),
            ),
        ] {
            let mut docs = Documents::new();
            docs.evidence[field] = bad;
            docs.pin();
            assert!(docs.check().is_err(), "{field}");
        }
    }
}
