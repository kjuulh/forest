use super::*;

fn env(brew: bool, stdin_tty: bool, stderr_tty: bool, ci: bool, no_prompt: bool) -> Env {
    Env {
        brew_on_path: brew,
        stdin_is_tty: stdin_tty,
        stderr_is_tty: stderr_tty,
        ci_set: ci,
        no_prompt_set: no_prompt,
    }
}

#[test]
fn non_macos_always_generic_hint() {
    for &platform in &[Platform::Linux, Platform::Other] {
        for &brew in &[true, false] {
            let e = env(brew, true, true, false, false);
            assert_eq!(classify(&e, platform), Action::Fail(InstallHint::Generic));
        }
    }
}

#[test]
fn macos_without_brew_generic_hint() {
    let e = env(false, true, true, false, false);
    assert_eq!(
        classify(&e, Platform::MacOs),
        Action::Fail(InstallHint::Generic)
    );
}

#[test]
fn macos_with_brew_and_tty_prompts() {
    let e = env(true, true, true, false, false);
    assert_eq!(classify(&e, Platform::MacOs), Action::PromptBrew);
}

#[test]
fn macos_brew_no_stdin_tty_no_prompt() {
    let e = env(true, false, true, false, false);
    assert_eq!(
        classify(&e, Platform::MacOs),
        Action::Fail(InstallHint::BrewSuggested)
    );
}

#[test]
fn macos_brew_no_stderr_tty_no_prompt() {
    let e = env(true, true, false, false, false);
    assert_eq!(
        classify(&e, Platform::MacOs),
        Action::Fail(InstallHint::BrewSuggested)
    );
}

#[test]
fn ci_suppresses_prompt() {
    let e = env(true, true, true, true, false);
    assert_eq!(
        classify(&e, Platform::MacOs),
        Action::Fail(InstallHint::BrewSuggested)
    );
}

#[test]
fn no_prompt_env_suppresses_prompt() {
    let e = env(true, true, true, false, true);
    assert_eq!(
        classify(&e, Platform::MacOs),
        Action::Fail(InstallHint::BrewSuggested)
    );
}

#[test]
fn generic_hint_text() {
    let msg = hint_message(InstallHint::Generic);
    assert!(msg.contains("cue is required but not installed"));
    assert!(msg.contains("https://cuelang.org/docs/install/"));
    assert!(!msg.contains("brew install"));
}

#[test]
fn brew_hint_text() {
    let msg = hint_message(InstallHint::BrewSuggested);
    assert!(msg.contains("cue is required but not installed"));
    assert!(msg.contains("brew install cue"));
    assert!(msg.contains("https://cuelang.org/docs/install/"));
}

#[test]
fn parse_yes_no_accepts_yes_variants() {
    for input in ["y\n", "Y\n", "yes\n", "YES\n", "Yes\n", "  y  \n"] {
        assert!(
            parse_yes_no_default_yes(input),
            "expected YES for {input:?}"
        );
    }
}

#[test]
fn parse_yes_no_defaults_yes_on_empty() {
    for input in ["\n", "", "   \n", "\t\n"] {
        assert!(
            parse_yes_no_default_yes(input),
            "expected default-YES for {input:?}"
        );
    }
}

#[test]
fn parse_yes_no_rejects_no_variants() {
    for input in ["n\n", "N\n", "no\n", "NO\n", "nope\n", "garbage\n", "0\n"] {
        assert!(
            !parse_yes_no_default_yes(input),
            "expected NO for {input:?}"
        );
    }
}
