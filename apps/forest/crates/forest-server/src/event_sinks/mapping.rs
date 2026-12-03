use rhai::{Dynamic, Engine, Scope};

pub const MAX_SCRIPT_BYTES: usize = 16 * 1024;

/// Compiles with the limits Forage runs mappings under, so a script Forest
/// accepts also loads at delivery. It does not run the script: that needs an
/// event and the sink kind, which Forage's preview has.
pub fn compile(script: &str) -> Result<(), String> {
    if script.trim().is_empty() {
        return Err("the mapping is empty".into());
    }
    if script.len() > MAX_SCRIPT_BYTES {
        return Err(format!(
            "the mapping is {} bytes; the limit is {MAX_SCRIPT_BYTES}",
            script.len()
        ));
    }
    let mut engine = Engine::new();
    engine.set_max_expr_depths(64, 32);
    engine.set_max_call_levels(32);
    engine.set_max_string_size(64 * 1024);
    engine.set_max_array_size(1_000);
    engine.set_max_map_size(1_000);
    engine.set_strict_variables(true);
    let mut scope = Scope::new();
    scope.push_constant("event", Dynamic::UNIT);
    engine
        .compile_with_scope(&scope, script)
        .map(|_| ())
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_script_using_the_event_compiles() {
        assert!(compile("#{ body: event.project }").is_ok());
    }

    #[test]
    fn a_syntax_error_is_reported() {
        assert!(compile("#{ body: ").is_err());
    }

    #[test]
    fn an_undefined_variable_is_refused() {
        assert!(compile("#{ body: nope }").is_err());
    }

    #[test]
    fn an_oversized_or_empty_script_is_refused() {
        assert!(compile(&format!("// {}", "x".repeat(MAX_SCRIPT_BYTES))).is_err());
        assert!(compile("  ").is_err());
    }
}
