//! How one line of Terraform output reads inside an outputs section.

use std::borrow::Cow;

const HIDDEN: &str = "(value hidden)";

pub(super) enum Line<'a> {
    Blank,
    Dropped,
    Entry(Cow<'a, str>),
    End,
}

fn starts_a_line(line: &str) -> bool {
    line.chars().next().is_some_and(|c| !c.is_whitespace())
}

pub(super) fn change(line: &str) -> Line<'_> {
    if line.trim().is_empty() {
        return Line::Blank;
    }
    if starts_a_line(line) {
        return Line::End;
    }
    let Some(entry) = line
        .strip_prefix("  ")
        .filter(|rest| !rest.starts_with(' '))
    else {
        return Line::Dropped;
    };
    if entry.starts_with("# (") && entry.ends_with(')') {
        return Line::Entry(Cow::Borrowed(line));
    }
    let named = ["+/- ", "-/+ ", "+ ", "- ", "~ "]
        .iter()
        .any(|action| entry.starts_with(action));
    match named.then(|| hidden(line, "(sensitive value)")).flatten() {
        Some(entry) => Line::Entry(entry),
        None => Line::Dropped,
    }
}

pub(super) fn output(line: &str) -> Line<'_> {
    if line.trim().is_empty() {
        return Line::Blank;
    }
    if !starts_a_line(line) || line.chars().all(|c| matches!(c, '}' | ']' | ')' | ',')) {
        return Line::Dropped;
    }
    let name = line.split(" = ").next().unwrap_or_default();
    let named = !name.is_empty() && name != line && !name.contains(char::is_whitespace);
    match named.then(|| hidden(line, "<sensitive>")).flatten() {
        Some(entry) => Line::Entry(entry),
        None => Line::End,
    }
}

fn hidden<'a>(line: &'a str, already: &str) -> Option<Cow<'a, str>> {
    let (name, value) = line.split_once("= ")?;
    Some(if value.trim() == already {
        Cow::Borrowed(line)
    } else {
        Cow::Owned(format!("{name}= {HIDDEN}"))
    })
}

/// Only a root output's own multi-line string is printed unindented, where
/// nothing tells its lines from the section's.
pub(super) fn opened(line: &str) -> Option<String> {
    let (_, marker) = line.split_once(" = <<")?;
    let word = !marker.is_empty()
        && marker
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_');
    (starts_a_line(line) && word).then(|| marker.to_string())
}
