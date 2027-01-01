//! Reading one credential value from stdin, so it never appears in argv.

use std::io::{IsTerminal, Read};

use anyhow::Context;

/// Read a value piped on stdin, dropping one trailing newline. Refuses when
/// stdin is a terminal, naming `hint` as the way to pipe it, rather than
/// waiting for typed input that would echo.
pub fn read_piped_stdin(what: &str, hint: &str) -> anyhow::Result<String> {
    let stdin = std::io::stdin();
    if stdin.is_terminal() {
        anyhow::bail!("pipe {what} on stdin. {hint}");
    }
    let mut value = String::new();
    stdin
        .lock()
        .read_to_string(&mut value)
        .with_context(|| format!("read {what} from stdin"))?;
    Ok(without_trailing_newline(value))
}

/// Drop one trailing `\n` or `\r\n`, as `printf '%s\n'` and `echo` add it.
pub fn without_trailing_newline(mut value: String) -> String {
    if value.ends_with('\n') {
        value.pop();
        if value.ends_with('\r') {
            value.pop();
        }
    }
    value
}

#[cfg(test)]
#[path = "stdin_value_tests.rs"]
mod tests;
