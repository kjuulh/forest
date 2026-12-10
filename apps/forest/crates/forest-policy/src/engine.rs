use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rhai::{AST, Dynamic, Engine, Scope};
use sha2::{Digest, Sha256};

use crate::context::{ReleaseContext, StageKind};
use crate::decision::{Decision, Outcome};

#[derive(Debug, Clone)]
pub struct Limits {
    pub max_script_bytes: usize,
    pub max_operations: u64,
    pub deadline: Duration,
    pub max_call_levels: usize,
    pub max_string_bytes: usize,
    pub max_collection_len: usize,
    pub max_log_lines: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_script_bytes: 32 * 1024,
            max_operations: 100_000,
            deadline: Duration::from_millis(50),
            max_call_levels: 32,
            max_string_bytes: 64 * 1024,
            max_collection_len: 1_000,
            max_log_lines: 50,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum PolicyError {
    #[error("policy `{name}` is {len} bytes; the limit is {max}")]
    TooLarge {
        name: String,
        len: usize,
        max: usize,
    },
    #[error("policy `{name}` does not compile: {message}")]
    Compile { name: String, message: String },
}

#[derive(Debug, Clone)]
pub struct CompiledPolicy {
    pub name: String,
    pub hash: String,
    ast: AST,
}

/// Errors, timeouts and limits become `require_human`, never `approve`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Evaluation {
    pub decision: Decision,
    pub error: Option<String>,
    pub log: Vec<String>,
}

pub fn compile(name: &str, script: &str, limits: &Limits) -> Result<CompiledPolicy, PolicyError> {
    if script.len() > limits.max_script_bytes {
        return Err(PolicyError::TooLarge {
            name: name.into(),
            len: script.len(),
            max: limits.max_script_bytes,
        });
    }
    let engine = engine(limits, None);
    let mut scope = Scope::new();
    scope.push_constant("release", Dynamic::UNIT);
    let ast = engine
        .compile_with_scope(&scope, script)
        .map_err(|e| PolicyError::Compile {
            name: name.into(),
            message: e.to_string(),
        })?;
    Ok(CompiledPolicy {
        name: name.into(),
        hash: hex::encode(Sha256::digest(script.as_bytes())),
        ast,
    })
}

pub fn evaluate(policy: &CompiledPolicy, release: &ReleaseContext, limits: &Limits) -> Evaluation {
    let log = Arc::new(Mutex::new(Vec::new()));
    let result = run(policy, release, limits, log.clone());
    let log = log.lock().map(|l| l.clone()).unwrap_or_default();
    match result {
        Ok(decision) => Evaluation {
            decision,
            error: None,
            log,
        },
        Err(error) => Evaluation {
            decision: Decision::require_human(format!("policy `{}` failed: {error}", policy.name)),
            error: Some(error),
            log,
        },
    }
}

/// Only the registered helpers make one, so a script cannot decide by
/// returning a map that looks like a decision.
#[derive(Debug, Clone)]
struct Returned {
    outcome: &'static str,
    reason: String,
    route: Option<String>,
}

fn run(
    policy: &CompiledPolicy,
    release: &ReleaseContext,
    limits: &Limits,
    log: Arc<Mutex<Vec<String>>>,
) -> Result<Decision, String> {
    let input = rhai::serde::to_dynamic(release)
        .map_err(|e| format!("release could not be passed to the script: {e}"))?;
    let engine = engine(limits, Some(log));
    let mut scope = Scope::new();
    scope.push_constant("release", input);
    let result = engine
        .eval_ast_with_scope::<Dynamic>(&mut scope, &policy.ast)
        .map_err(|e| e.to_string())?;
    if result.is_unit() {
        return Err("the script returned no decision".into());
    }
    let returned = result
        .try_cast::<Returned>()
        .ok_or("the script must end with approve(), require_human(), deny() or route()")?;
    let outcome = match (returned.outcome, returned.route) {
        ("approve", None) => Outcome::Approve,
        ("require_human", None) => Outcome::RequireHuman,
        ("deny", None) => Outcome::Deny,
        ("route", Some(route)) => {
            if release.stage.kind != StageKind::Stage {
                return Err(format!(
                    "route `{route}` returned at an approval gate, which has no routes"
                ));
            }
            if !release.routes.contains(&route) {
                return Err(format!(
                    "route `{route}` is not one this stage declares ({})",
                    release.routes.join(", ")
                ));
            }
            Outcome::Route(route)
        }
        (other, _) => return Err(format!("unknown outcome `{other}`")),
    };
    Ok(Decision {
        outcome,
        reason: returned.reason,
    })
}

fn returned(outcome: &'static str, reason: &str, route: Option<&str>) -> Returned {
    Returned {
        outcome,
        reason: reason.to_string(),
        route: route.map(str::to_string),
    }
}

fn engine(limits: &Limits, log: Option<Arc<Mutex<Vec<String>>>>) -> Engine {
    let mut engine = Engine::new();
    engine.set_max_operations(limits.max_operations);
    engine.set_max_expr_depths(64, 32);
    engine.set_max_call_levels(limits.max_call_levels);
    engine.set_max_string_size(limits.max_string_bytes);
    engine.set_max_array_size(limits.max_collection_len);
    engine.set_max_map_size(limits.max_collection_len);
    engine.set_strict_variables(true);
    engine.disable_symbol("eval");

    let started = Instant::now();
    let deadline = limits.deadline;
    engine.on_progress(move |_| {
        (started.elapsed() > deadline).then(|| Dynamic::from("policy exceeded its time limit"))
    });

    let max_lines = limits.max_log_lines;
    let sink = log.clone();
    engine.on_print(move |s| push_line(&sink, max_lines, s));
    engine.on_debug(move |s, _, _| push_line(&log, max_lines, s));

    engine.register_type_with_name::<Returned>("Decision");
    engine.register_fn("approve", |reason: &str| returned("approve", reason, None));
    engine.register_fn("require_human", |reason: &str| {
        returned("require_human", reason, None)
    });
    engine.register_fn("deny", |reason: &str| returned("deny", reason, None));
    engine.register_fn("route", |name: &str, reason: &str| {
        returned("route", reason, Some(name))
    });
    engine
}

fn push_line(sink: &Option<Arc<Mutex<Vec<String>>>>, max: usize, line: &str) {
    if let Some(sink) = sink
        && let Ok(mut lines) = sink.lock()
        && lines.len() < max
    {
        lines.push(line.to_string());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::StageInfo;

    fn release(kind: StageKind, routes: &[&str]) -> ReleaseContext {
        ReleaseContext {
            organisation: "understory".into(),
            project: "shiitake".into(),
            environment: "prod".into(),
            destinations: vec![],
            branch: Some("main".into()),
            commit: None,
            source_type: Some("ci".into()),
            annotator: None,
            images: vec![],
            plan: None,
            stage: StageInfo {
                id: "plan-prod".into(),
                kind,
            },
            routes: routes.iter().map(|r| r.to_string()).collect(),
        }
    }

    fn eval(script: &str, release: &ReleaseContext) -> Evaluation {
        let limits = Limits::default();
        evaluate(&compile("t", script, &limits).unwrap(), release, &limits)
    }

    #[test]
    fn a_script_reads_the_release_and_returns_its_decision() {
        let got = eval(
            r#"if release.environment == "prod" { deny("not today") } else { approve("fine") }"#,
            &release(StageKind::Approval, &[]),
        );
        assert_eq!(got.decision.outcome, Outcome::Deny);
        assert_eq!(got.decision.reason, "not today");
    }

    #[test]
    fn a_script_error_requires_a_human() {
        let got = eval("release.nope.deeper", &release(StageKind::Approval, &[]));
        assert_eq!(got.decision.outcome, Outcome::RequireHuman);
        assert!(got.error.is_some());
    }

    #[test]
    fn a_script_that_runs_forever_requires_a_human() {
        let got = eval("loop {}", &release(StageKind::Approval, &[]));
        assert_eq!(got.decision.outcome, Outcome::RequireHuman);
    }

    #[test]
    fn returning_nothing_or_a_plain_value_requires_a_human() {
        for script in [
            "()",
            "true",
            r#"#{outcome: "approve", reason: "looks like one"}"#,
        ] {
            let got = eval(script, &release(StageKind::Approval, &[]));
            assert_eq!(got.decision.outcome, Outcome::RequireHuman, "{script}");
        }
    }

    #[test]
    fn an_undeclared_route_requires_a_human() {
        let got = eval(
            r#"route("prod-now", "why not")"#,
            &release(StageKind::Stage, &["via-staging"]),
        );
        assert_eq!(got.decision.outcome, Outcome::RequireHuman);
        let got = eval(
            r#"route("via-staging", "default")"#,
            &release(StageKind::Stage, &["via-staging"]),
        );
        assert_eq!(got.decision.outcome, Outcome::Route("via-staging".into()));
    }

    #[test]
    fn a_route_at_the_approval_gate_requires_a_human() {
        let got = eval(r#"route("x", "y")"#, &release(StageKind::Approval, &["x"]));
        assert_eq!(got.decision.outcome, Outcome::RequireHuman);
    }

    #[test]
    fn print_is_captured_and_capped() {
        let got = eval(
            r#"for i in 0..100 { print(`line ${i}`) } approve("ok")"#,
            &release(StageKind::Approval, &[]),
        );
        assert_eq!(got.log.len(), 50);
    }

    #[test]
    fn an_oversized_script_is_refused_at_compile() {
        let limits = Limits::default();
        let script = "1;".repeat(limits.max_script_bytes);
        assert!(matches!(
            compile("big", &script, &limits),
            Err(PolicyError::TooLarge { .. })
        ));
    }

    #[test]
    fn the_clock_is_not_available_to_scripts() {
        assert!(
            compile("t", "timestamp()", &Limits::default()).is_err() || {
                let got = eval(
                    "timestamp(); approve(\"x\")",
                    &release(StageKind::Approval, &[]),
                );
                got.decision.outcome == Outcome::RequireHuman
            }
        );
    }

    #[test]
    fn eval_is_not_available_to_scripts() {
        assert!(compile("e", r#"eval("1")"#, &Limits::default()).is_err());
    }
}
