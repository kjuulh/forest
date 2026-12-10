use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rhai::{Dynamic, Engine, Scope};
use serde_json::Value;

pub const MAX_SCRIPT_BYTES: usize = 16 * 1024;

const MAX_OPERATIONS: u64 = 100_000;
const DEADLINE: Duration = Duration::from_millis(50);
const MAX_PRINTS: usize = 50;

#[derive(Debug, Clone, PartialEq)]
pub enum MappingOutcome {
    Payload(Value),
    Skip,
    Error(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct MappingRun {
    pub outcome: MappingOutcome,
    pub prints: Vec<String>,
}

fn engine(prints: Option<Arc<Mutex<Vec<String>>>>) -> Engine {
    let mut engine = Engine::new();
    engine.set_max_operations(MAX_OPERATIONS);
    engine.set_max_expr_depths(64, 32);
    engine.set_max_call_levels(32);
    engine.set_max_string_size(64 * 1024);
    engine.set_max_array_size(1_000);
    engine.set_max_map_size(1_000);
    engine.set_strict_variables(true);

    let started = Instant::now();
    engine.on_progress(move |_| {
        (started.elapsed() > DEADLINE).then(|| Dynamic::from("mapping exceeded its time limit"))
    });

    let sink = prints.clone();
    engine.on_print(move |s| push_print(&sink, s.to_string()));
    engine.on_debug(move |s, _, _| push_print(&prints, s.to_string()));
    engine
}

fn push_print(sink: &Option<Arc<Mutex<Vec<String>>>>, line: String) {
    if let Some(sink) = sink
        && let Ok(mut lines) = sink.lock()
        && lines.len() < MAX_PRINTS
    {
        lines.push(line);
    }
}

pub fn compile(script: &str) -> Result<(), String> {
    if script.len() > MAX_SCRIPT_BYTES {
        return Err(format!(
            "the mapping is {} bytes; the limit is {MAX_SCRIPT_BYTES}",
            script.len()
        ));
    }
    let engine = engine(None);
    let mut scope = Scope::new();
    scope.push_constant("event", Dynamic::UNIT);
    engine
        .compile_with_scope(&scope, script)
        .map(|_| ())
        .map_err(|e| e.to_string())
}

pub fn run(script: &str, event: &Value) -> MappingRun {
    let prints = Arc::new(Mutex::new(Vec::new()));
    let outcome = evaluate(script, event, prints.clone());
    let prints = prints.lock().map(|p| p.clone()).unwrap_or_default();
    MappingRun { outcome, prints }
}

fn evaluate(script: &str, event: &Value, prints: Arc<Mutex<Vec<String>>>) -> MappingOutcome {
    if let Err(e) = compile(script) {
        return MappingOutcome::Error(e);
    }
    let input = match rhai::serde::to_dynamic(event) {
        Ok(d) => d,
        Err(e) => return MappingOutcome::Error(format!("event could not be passed to the script: {e}")),
    };
    let engine = engine(Some(prints));
    let mut scope = Scope::new();
    scope.push_constant("event", input);
    match engine.eval_with_scope::<Dynamic>(&mut scope, script) {
        Ok(result) if result.is_unit() => MappingOutcome::Skip,
        Ok(result) => match rhai::serde::from_dynamic::<Value>(&result) {
            Ok(v @ (Value::Object(_) | Value::Array(_))) => MappingOutcome::Payload(v),
            Ok(_) => MappingOutcome::Error(
                "the mapping must return a map, an array of maps, or () to skip".into(),
            ),
            Err(e) => MappingOutcome::Error(format!("the mapping returned a value that is not JSON: {e}")),
        },
        Err(e) => MappingOutcome::Error(e.to_string()),
    }
}
