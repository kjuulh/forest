use std::collections::HashMap;

use clap::Parser;

use super::MetadataArgs;

#[derive(Parser)]
struct Cli {
    #[command(flatten)]
    metadata: MetadataArgs,
}

fn args(argv: &[&str]) -> MetadataArgs {
    Cli::try_parse_from(std::iter::once("forest").chain(argv.iter().copied()))
        .expect("parses")
        .metadata
}

fn env(name: &str) -> Option<String> {
    match name {
        "GRUND_TOKEN" => Some("from-env".into()),
        "EMPTY" => Some(String::new()),
        _ => None,
    }
}

fn no_stdin(_: &str) -> anyhow::Result<String> {
    panic!("stdin must not be read without --metadata-stdin")
}

fn map(pairs: &[(&str, &str)]) -> HashMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

#[test]
fn argv_env_and_stdin_values_are_merged() {
    let a = args(&[
        "--metadata",
        "url=https://x",
        "--metadata-from-env",
        "grund_token=GRUND_TOKEN",
        "--metadata-stdin",
        "provider_token",
    ]);
    let got = a
        .resolve_with(env, |key| {
            assert_eq!(key, "provider_token");
            Ok("from-stdin".into())
        })
        .unwrap();
    assert_eq!(
        got,
        map(&[
            ("url", "https://x"),
            ("grund_token", "from-env"),
            ("provider_token", "from-stdin"),
        ])
    );
}

#[test]
fn argv_alone_works_as_before() {
    let got = args(&["--metadata", "a=1", "--metadata", "b=x=y"])
        .resolve_with(env, no_stdin)
        .unwrap();
    assert_eq!(got, map(&[("a", "1"), ("b", "x=y")]));
}

#[test]
fn an_unset_or_empty_variable_is_refused_by_name() {
    for var in ["MISSING", "EMPTY"] {
        let pair = format!("k={var}");
        let err = args(&["--metadata-from-env", &pair])
            .resolve_with(env, no_stdin)
            .unwrap_err()
            .to_string();
        assert!(err.contains(var) && err.contains("'k'"), "{err}");
    }
}

#[test]
fn an_empty_stdin_value_is_refused() {
    let err = args(&["--metadata-stdin", "k"])
        .resolve_with(env, |_| Ok(String::new()))
        .unwrap_err()
        .to_string();
    assert!(err.contains("empty"), "{err}");
}

#[test]
fn a_key_from_two_sources_is_refused_without_its_value() {
    let err = args(&[
        "--metadata",
        "grund_token=argv-value",
        "--metadata-from-env",
        "grund_token=GRUND_TOKEN",
    ])
    .resolve_with(env, no_stdin)
    .unwrap_err()
    .to_string();
    assert!(err.contains("more than once"), "{err}");
    assert!(
        !err.contains("argv-value") && !err.contains("from-env"),
        "{err}"
    );
}

#[test]
fn malformed_pairs_are_refused() {
    for argv in [
        ["--metadata", "novalue"],
        ["--metadata", "=v"],
        ["--metadata-from-env", "k"],
    ] {
        assert!(args(&argv).resolve_with(env, no_stdin).is_err(), "{argv:?}");
    }
}

#[test]
fn stdin_takes_one_key() {
    let parsed = Cli::try_parse_from(["forest", "--metadata-stdin", "a", "--metadata-stdin", "b"]);
    assert!(parsed.is_err());
}
