use serde::Deserialize;
use serde_json::Value;

use crate::context::ReleaseContext;
use crate::decision::{Decision, Outcome};
use crate::engine::{CompiledPolicy, Limits, evaluate};
use crate::plan::reduce;

/// `terraform_plan` is raw `terraform show -json`; it replaces
/// `release.plan` after [`reduce`], as the server does.
#[derive(Debug, Clone, Deserialize)]
pub struct Fixture {
    #[serde(skip)]
    pub name: String,
    pub release: ReleaseContext,
    #[serde(default)]
    pub terraform_plan: Option<Value>,
    pub expect: Outcome,
}

impl Fixture {
    pub fn parse(name: &str, json: &str) -> Result<Self, serde_json::Error> {
        let mut fixture: Fixture = serde_json::from_str(json)?;
        fixture.name = name.into();
        Ok(fixture)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FixtureResult {
    pub name: String,
    pub expected: Outcome,
    pub got: Decision,
    pub error: Option<String>,
}

impl FixtureResult {
    pub fn passed(&self) -> bool {
        self.got.outcome == self.expected
    }
}

pub fn run_fixtures(
    policy: &CompiledPolicy,
    fixtures: &[Fixture],
    limits: &Limits,
) -> Vec<FixtureResult> {
    fixtures
        .iter()
        .map(|f| {
            let mut release = f.release.clone();
            if let Some(raw) = &f.terraform_plan {
                match reduce(raw) {
                    Ok(plan) => release.plan = Some(plan),
                    Err(e) => {
                        return FixtureResult {
                            name: f.name.clone(),
                            expected: f.expect.clone(),
                            got: Decision::require_human(format!("fixture plan: {e}")),
                            error: Some(e.to_string()),
                        };
                    }
                }
            }
            let evaluation = evaluate(policy, &release, limits);
            FixtureResult {
                name: f.name.clone(),
                expected: f.expect.clone(),
                got: evaluation.decision,
                error: evaluation.error,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::compile;

    #[test]
    fn the_shipped_image_only_policy_passes_its_fixtures() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures");
        let limits = Limits::default();
        let script = std::fs::read_to_string(dir.join("image-only.rhai")).unwrap();
        let policy = compile("image-only", &script, &limits).unwrap();
        let mut fixtures = Vec::new();
        for entry in std::fs::read_dir(dir.join("image-only")).unwrap() {
            let path = entry.unwrap().path();
            let name = path.file_stem().unwrap().to_string_lossy().to_string();
            fixtures.push(Fixture::parse(&name, &std::fs::read_to_string(&path).unwrap()).unwrap());
        }
        assert_eq!(fixtures.len(), 10);
        let failed: Vec<_> = run_fixtures(&policy, &fixtures, &limits)
            .into_iter()
            .filter(|r| !r.passed())
            .map(|r| {
                format!(
                    "{}: expected {:?}, got {:?} ({})",
                    r.name, r.expected, r.got.outcome, r.got.reason
                )
            })
            .collect();
        assert!(failed.is_empty(), "{failed:#?}");
    }
}
