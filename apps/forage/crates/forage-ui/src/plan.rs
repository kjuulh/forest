#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanText<'a> {
    pub summary: Option<&'a str>,
    pub body: &'a str,
    pub long: bool,
}

impl<'a> PlanText<'a> {
    pub fn parse(text: &'a str) -> Self {
        let (summary, body) = text
            .split_once('\n')
            .and_then(|(first, rest)| {
                let body = rest.strip_prefix('\n')?;
                is_forest_summary(first).then_some((Some(first), body))
            })
            .unwrap_or((None, text));
        let long =
            body.encode_utf16().take(4097).count() > 4096 || body.lines().take(41).count() > 40;
        Self {
            summary,
            body,
            long,
        }
    }
}

fn is_forest_summary(line: &str) -> bool {
    let Some(mut counts) = line
        .strip_prefix("Plan: ")
        .and_then(|s| s.strip_suffix(" to replace."))
    else {
        return false;
    };
    for suffix in [" to add, ", " to change, ", " to destroy; ", " to forget, "] {
        let Some((count, rest)) = counts.split_once(suffix) else {
            return false;
        };
        if !is_count(count) {
            return false;
        }
        counts = rest;
    }
    is_count(counts)
}

fn is_count(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit())
}
