use serde::Deserialize;

pub const MAX_ERRORS: usize = 8;
const MAX_DETAIL_CHARS: usize = 600;
const MAX_NAME_CHARS: usize = 200;
const MIN_OPAQUE_RUN: usize = 40;
const MASK: &str = "***";

#[derive(Deserialize)]
struct Line {
    #[serde(rename = "@level")]
    level: String,
    diagnostic: Option<Diagnostic>,
}

#[derive(Deserialize)]
struct Diagnostic {
    severity: String,
    #[serde(default)]
    summary: String,
    #[serde(default)]
    detail: String,
    address: Option<String>,
    range: Option<Range>,
}

#[derive(Deserialize)]
struct Range {
    filename: String,
    start: Position,
}

#[derive(Deserialize)]
struct Position {
    line: u64,
}

/// The errors in OpenTofu `-json` output, as text a release may show. Source
/// snippets and evaluated values are dropped and credential-shaped text is
/// masked; an author can still encode a value into a message deliberately.
pub fn errors(json_lines: &[u8], mask: impl Fn(&str) -> String) -> Vec<String> {
    let mut errors: Vec<String> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut omitted = 0;
    for line in json_lines.split(|byte| *byte == b'\n') {
        let Ok(Line {
            level,
            diagnostic: Some(diagnostic),
        }) = serde_json::from_slice(line)
        else {
            continue;
        };
        if level != "error" || diagnostic.severity != "error" {
            continue;
        }
        let error = diagnostic.render(&mask);
        if !seen.insert(error.clone()) {
            continue;
        }
        if errors.len() == MAX_ERRORS {
            omitted += 1;
        } else {
            errors.push(error);
        }
    }
    if omitted > 0 {
        errors.push(format!("Errors not shown: {omitted}"));
    }
    errors
}

impl Diagnostic {
    fn render(&self, mask: impl Fn(&str) -> String) -> String {
        let mut out = format!("Error: {}", redact(&mask(&self.summary), MAX_NAME_CHARS));
        if let Some(range) = &self.range {
            out.push_str(&format!(
                " ({}:{})",
                single_line(&mask(&range.filename), MAX_NAME_CHARS),
                range.start.line
            ));
        }
        if let Some(address) = self.address.as_deref().filter(|a| !a.is_empty()) {
            out.push_str(&format!(" at {}", redact(&mask(address), MAX_NAME_CHARS)));
        }
        let detail = redact(&mask(&self.detail), MAX_DETAIL_CHARS);
        if !detail.is_empty() {
            out.push_str(": ");
            out.push_str(&detail);
        }
        out
    }
}

fn opaque(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '=')
}

fn invisible(c: char) -> bool {
    matches!(
        c,
        '\u{00ad}'
            | '\u{061c}'
            | '\u{180e}'
            | '\u{200b}'..='\u{200f}'
            | '\u{202a}'..='\u{202e}'
            | '\u{2060}'..='\u{206f}'
            | '\u{feff}'
    )
}

fn access_key_id(word: &str) -> bool {
    word.len() == 20
        && (word.starts_with("AKIA") || word.starts_with("ASIA"))
        && word
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
}

fn masked(run: &str, out: &mut String) {
    if run.len() >= MIN_OPAQUE_RUN {
        out.push_str(MASK);
        return;
    }
    let mut word = String::new();
    for c in run.chars().chain([' ']) {
        if c.is_ascii_alphanumeric() {
            word.push(c);
            continue;
        }
        out.push_str(if access_key_id(&word) { MASK } else { &word });
        word.clear();
        if c != ' ' {
            out.push(c);
        }
    }
}

fn redact(text: &str, max_chars: usize) -> String {
    let mut out = String::new();
    let mut run = String::new();
    for c in text.chars().filter(|c| !invisible(*c)) {
        if opaque(c) {
            run.push(c);
            continue;
        }
        masked(&run, &mut out);
        run.clear();
        out.push(if c.is_whitespace() || c.is_control() {
            ' '
        } else {
            c
        });
    }
    masked(&run, &mut out);
    single_line(&out, max_chars)
}

fn single_line(text: &str, max_chars: usize) -> String {
    let words: Vec<&str> = text
        .split(|c: char| c.is_whitespace() || c.is_control() || invisible(c))
        .filter(|word| !word.is_empty())
        .collect();
    let line = words.join(" ");
    if line.chars().count() <= max_chars {
        return line;
    }
    let mut cut: String = line.chars().take(max_chars).collect();
    cut.push('…');
    cut
}

#[cfg(test)]
mod tests {
    use super::*;

    fn diagnostic(level: &str, body: serde_json::Value) -> String {
        serde_json::json!({"@level": level, "@message": "x", "type": "diagnostic", "diagnostic": body})
            .to_string()
    }

    #[test]
    fn an_error_keeps_its_summary_location_and_detail_but_not_its_snippet() {
        let log = [
            r#"{"@level":"info","@message":"OpenTofu 1.13.11","type":"version"}"#.to_owned(),
            diagnostic(
                "error",
                serde_json::json!({
                    "severity": "error",
                    "summary": "Invalid function argument",
                    "detail": "Invalid value for \"path\" parameter:\nno file exists at \"./data/mfa_policy.json\"",
                    "range": {"filename": "manage-users.tf", "start": {"line": 22, "column": 20, "byte": 774}},
                    "snippet": {
                        "code": "policy = file(var.secret_path)",
                        "values": [{"traversal": "var.secret_path", "statement": "is \"snippet-only-value\""}],
                    },
                }),
            ),
        ]
        .join("\n");
        assert_eq!(
            errors(log.as_bytes(), str::to_owned),
            [
                "Error: Invalid function argument (manage-users.tf:22): Invalid value for \"path\" \
                 parameter: no file exists at \"./data/mfa_policy.json\""
            ]
        );
    }

    #[test]
    fn a_resource_error_names_its_address() {
        let log = diagnostic(
            "error",
            serde_json::json!({
                "severity": "error",
                "summary": "reading IAM Role (Example): AccessDenied",
                "detail": "",
                "address": "module.reader.aws_iam_role.this",
            }),
        );
        assert_eq!(
            errors(log.as_bytes(), str::to_owned),
            ["Error: reading IAM Role (Example): AccessDenied at module.reader.aws_iam_role.this"]
        );
    }

    #[test]
    fn warnings_and_unparseable_lines_are_not_errors() {
        let log = [
            diagnostic(
                "warn",
                serde_json::json!({"severity": "warning", "summary": "Deprecated", "detail": ""}),
            ),
            "Error: plain text is never trusted".to_owned(),
            r#"{"@level":"error","@message":"no diagnostic"}"#.to_owned(),
        ]
        .join("\n");
        assert!(errors(log.as_bytes(), str::to_owned).is_empty());
    }

    #[test]
    fn credential_shaped_text_is_masked() {
        let secret = "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY";
        let encoded = "d0phbHJYVXRuRkVNSS9LN01ERU5HL2JQeFJmaUNZRVhBTVBMRUtFWQ==";
        let log = diagnostic(
            "error",
            serde_json::json!({
                "severity": "error",
                "summary": "Resource precondition failed",
                "detail": format!("id AKIAIOSFODNN7EXAMPLE env aws_access_key_id=ASIAIOSFODNN7EXAMPLE key {secret} encoded {encoded} split {}\u{200b}{} role arn:aws:iam::123456789012:role/ForestNativeIamCorePlan", &secret[..20], &secret[20..]),
                "range": {"filename": "modules/identitycenter/permissionsets/administrators.tf", "start": {"line": 7}},
            }),
        );
        let [error] = errors(log.as_bytes(), str::to_owned).try_into().unwrap();
        assert_eq!(
            error,
            "Error: Resource precondition failed \
             (modules/identitycenter/permissionsets/administrators.tf:7): id *** env \
             aws_access_key_id=*** key *** encoded *** split *** role \
             arn:aws:iam::123456789012:role/ForestNativeIamCorePlan"
        );
    }

    #[test]
    fn repeated_errors_collapse_and_a_flood_is_cut_off() {
        let one = |n: usize| {
            diagnostic(
                "error",
                serde_json::json!({"severity": "error", "summary": format!("failure {n}"), "detail": "x".repeat(2000)}),
            )
        };
        let log = (0..MAX_ERRORS + 3)
            .flat_map(|n| [one(n), one(n)])
            .collect::<Vec<_>>()
            .join("\n");
        let errors = errors(log.as_bytes(), str::to_owned);
        assert_eq!(errors.len(), MAX_ERRORS + 1);
        assert_eq!(errors[MAX_ERRORS], "Errors not shown: 3");
        assert!(errors[0].ends_with("***"), "{}", errors[0]);
        let long = diagnostic(
            "error",
            serde_json::json!({"severity": "error", "summary": "s", "detail": "word ".repeat(500)}),
        );
        let [error] = super::errors(long.as_bytes(), str::to_owned)
            .try_into()
            .unwrap();
        assert!(error.ends_with('…'));
        assert!(error.chars().count() < MAX_DETAIL_CHARS + 20);
    }

    #[test]
    fn a_known_secret_is_masked_before_the_detail_is_cut() {
        let detail = format!("{}tok-secret-value", "x ".repeat(296));
        let log = format!(
            "{{\"@level\":\"error\",\"diagnostic\":{{\"severity\":\"error\",\"summary\":\"bad\",\"detail\":\"{detail}\"}}}}\n"
        );
        let [error] = super::errors(log.as_bytes(), |text| {
            text.replace("tok-secret-value", "***")
        })
        .try_into()
        .unwrap();
        assert!(!error.contains("tok-"), "{error}");
    }
}
