use std::borrow::Cow;

#[cfg(test)]
mod tests;

const HIDDEN: &str = "(value hidden)";

/// Feed one command's output, or one stored log attempt, a line at a time.
#[derive(Debug, Default)]
pub struct OutputValues {
    section: Section,
    blank: bool,
    dropped: bool,
}

#[derive(Debug, Default)]
enum Section {
    #[default]
    Text,
    Changes,
    Outputs {
        heredoc: Option<String>,
    },
}

enum Line<'a> {
    Blank,
    Dropped,
    Entry(Cow<'a, str>),
    End,
}

impl OutputValues {
    /// Nothing is yielded for a line that was part of a value.
    pub fn line<'a>(&mut self, line: &'a str) -> impl Iterator<Item = Cow<'a, str>> + use<'a> {
        let read = match &mut self.section {
            Section::Text => Line::End,
            Section::Changes => change(line),
            Section::Outputs { heredoc } => match heredoc {
                Some(end) => {
                    if line == end {
                        *heredoc = None;
                    }
                    Line::Dropped
                }
                None => {
                    let read = output(line);
                    if !matches!(read, Line::Blank | Line::End) {
                        *heredoc = opened(line);
                    }
                    read
                }
            },
        };
        let (blank, shown) = match read {
            Line::Blank => {
                self.blank = true;
                (false, None)
            }
            Line::Dropped => {
                self.dropped = true;
                (false, None)
            }
            Line::Entry(entry) => (self.blank && !self.dropped, Some(entry)),
            Line::End => {
                self.section = match line {
                    "Changes to Outputs:" => Section::Changes,
                    "Outputs:" => Section::Outputs { heredoc: None },
                    _ => Section::Text,
                };
                (self.blank, Some(Cow::Borrowed(line)))
            }
        };
        if shown.is_some() {
            self.blank = false;
            self.dropped = false;
        }
        [blank.then_some(Cow::Borrowed("")), shown]
            .into_iter()
            .flatten()
    }
}

pub fn hide(text: &str) -> String {
    let mut values = OutputValues::default();
    let mut shown = String::with_capacity(text.len());
    for line in text.lines().flat_map(|line| values.line(line)) {
        shown.push_str(&line);
        shown.push('\n');
    }
    if !text.ends_with('\n') {
        shown.pop();
    }
    shown
}

fn starts_a_line(line: &str) -> bool {
    line.chars().next().is_some_and(|c| !c.is_whitespace())
}

fn change(line: &str) -> Line<'_> {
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

fn output(line: &str) -> Line<'_> {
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
fn opened(line: &str) -> Option<String> {
    let (_, marker) = line.split_once(" = <<")?;
    let word = !marker.is_empty()
        && marker
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_');
    (starts_a_line(line) && word).then(|| marker.to_string())
}
