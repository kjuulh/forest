//! Destination metadata from argv, environment variables or stdin.
//!
//! `--metadata key=value` puts the value in the process list and shell
//! history. A credential can instead name an environment variable
//! (`--metadata-from-env key=ENV_VAR`) or arrive on stdin
//! (`--metadata-stdin key`), the way `docker login --password-stdin` does.

use std::collections::HashMap;

use crate::cli::stdin_value::read_piped_stdin;

#[derive(clap::Args, Debug, Default)]
pub struct MetadataArgs {
    /// Set a metadata key, as `key=value`. Repeatable. The value is visible in
    /// the process list: pass credentials with `--metadata-from-env` or
    /// `--metadata-stdin` instead
    #[arg(long = "metadata", value_name = "KEY=VALUE")]
    pub metadata: Vec<String>,

    /// Set a metadata key to the value of an environment variable, as
    /// `key=ENV_VAR`. Repeatable. Refused if the variable is unset or empty
    #[arg(long = "metadata-from-env", value_name = "KEY=ENV_VAR")]
    pub from_env: Vec<String>,

    /// Set this metadata key to the value piped on stdin (one trailing newline
    /// is dropped). Refused if stdin is a terminal or the value is empty
    #[arg(long = "metadata-stdin", value_name = "KEY")]
    pub stdin: Option<String>,
}

impl MetadataArgs {
    /// Every key and value, reading the process environment and stdin.
    pub fn resolve(&self) -> anyhow::Result<HashMap<String, String>> {
        self.resolve_with(
            |name| std::env::var(name).ok(),
            |key| {
                read_piped_stdin(
                    &format!("the value of metadata key '{key}'"),
                    &format!("Example: `printf '%s' \"$TOKEN\" | forest destination … --metadata-stdin {key}`"),
                )
            },
        )
    }

    /// `resolve` with the environment and stdin supplied, for tests.
    pub fn resolve_with(
        &self,
        env: impl Fn(&str) -> Option<String>,
        stdin: impl FnOnce(&str) -> anyhow::Result<String>,
    ) -> anyhow::Result<HashMap<String, String>> {
        let mut out = self
            .metadata
            .iter()
            .map(|m| split_pair(m, "--metadata requires 'key=value'"))
            .collect::<anyhow::Result<HashMap<_, _>>>()?;

        for pair in &self.from_env {
            let (key, var) = split_pair(pair, "--metadata-from-env requires 'key=ENV_VAR'")?;
            let value = env(&var).filter(|v| !v.is_empty()).ok_or_else(|| {
                anyhow::anyhow!(
                    "environment variable {var} for metadata key '{key}' is unset or empty"
                )
            })?;
            insert_once(&mut out, key, value)?;
        }

        if let Some(key) = &self.stdin {
            let value = stdin(key)?;
            if value.is_empty() {
                anyhow::bail!("the value of metadata key '{key}' on stdin is empty");
            }
            insert_once(&mut out, key.clone(), value)?;
        }

        Ok(out)
    }
}

fn split_pair(pair: &str, usage: &str) -> anyhow::Result<(String, String)> {
    pair.split_once('=')
        .filter(|(k, _)| !k.is_empty())
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .ok_or_else(|| anyhow::anyhow!("{usage}"))
}

fn insert_once(
    out: &mut HashMap<String, String>,
    key: String,
    value: String,
) -> anyhow::Result<()> {
    if out.contains_key(&key) {
        anyhow::bail!("metadata key '{key}' is given more than once");
    }
    out.insert(key, value);
    Ok(())
}

#[cfg(test)]
#[path = "metadata_input_tests.rs"]
mod tests;
