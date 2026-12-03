use std::fmt::Display;

pub const MAX_SELECTORS: usize = 64;
const MAX_PATTERN_CHARS: usize = 128;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum SelectorKind {
    Destination,
    Environment,
    Project,
    Integration,
}

impl SelectorKind {
    pub const ALL: [SelectorKind; 4] = [
        SelectorKind::Destination,
        SelectorKind::Environment,
        SelectorKind::Project,
        SelectorKind::Integration,
    ];

    pub fn as_str(&self) -> &'static str {
        match self {
            SelectorKind::Destination => "destination",
            SelectorKind::Environment => "environment",
            SelectorKind::Project => "project",
            SelectorKind::Integration => "integration",
        }
    }

    fn parse(kind: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.as_str() == kind)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Selector {
    pub kind: SelectorKind,
    pub pattern: String,
}

impl Selector {
    pub fn parse(selector: &str) -> Result<Self, String> {
        let invalid = |why: &str| {
            Err(format!(
                "'{selector}' is not a valid use-policy selector: {why}; the form is \
                 destination:<name>, environment:<name>, project:<name> or integration:<id>, \
                 with '*' matching any characters but '/' and '**' matching any characters"
            ))
        };
        let Some((kind, pattern)) = selector.split_once(':') else {
            return invalid("it has no kind");
        };
        let Some(kind) = SelectorKind::parse(kind) else {
            return invalid("the kind is unknown");
        };
        if pattern.is_empty() || pattern.chars().count() > MAX_PATTERN_CHARS {
            return invalid("the name is empty or longer than 128 characters");
        }
        if !pattern
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/' | '*'))
        {
            return invalid(
                "the name has characters other than A-Z, a-z, 0-9, '-', '_', '.', '/' and '*'",
            );
        }
        Ok(Self {
            kind,
            pattern: pattern.to_string(),
        })
    }

    pub fn matches(&self, value: &str) -> bool {
        glob(self.pattern.as_bytes(), value.as_bytes())
    }
}

impl Display for Selector {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}:{}", self.kind.as_str(), self.pattern)
    }
}

/// `**` matches any run of characters; `*` matches any run without a `/`, so
/// `destination:flux-dev/*` covers `flux-dev/a` but not `flux-dev/a/b`.
fn glob(pattern: &[u8], value: &[u8]) -> bool {
    match pattern {
        [] => value.is_empty(),
        [b'*', b'*', rest @ ..] => (0..=value.len()).any(|i| glob(rest, &value[i..])),
        [b'*', rest @ ..] => {
            let segment = value.iter().position(|&c| c == b'/').unwrap_or(value.len());
            (0..=segment).any(|i| glob(rest, &value[i..]))
        }
        [c, rest @ ..] => value.first() == Some(c) && glob(rest, &value[1..]),
    }
}

/// Sorted and de-duplicated, so the same set always compares equal. An empty
/// policy allows any use within the organisation.
pub fn normalise(selectors: &[String]) -> Result<Vec<Selector>, String> {
    let mut parsed = selectors
        .iter()
        .map(|s| Selector::parse(s.trim()))
        .collect::<Result<Vec<_>, _>>()?;
    parsed.sort();
    parsed.dedup();
    if parsed.len() > MAX_SELECTORS {
        return Err(format!(
            "a use policy has at most {MAX_SELECTORS} selectors"
        ));
    }
    Ok(parsed)
}

/// Where a secret is about to be used. A field the caller does not know stays
/// `None` and matches no selector of its kind.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SecretUse {
    pub destination: Option<String>,
    pub environment: Option<String>,
    pub project: Option<String>,
    pub integration: Option<String>,
}

impl SecretUse {
    pub fn get(&self, kind: SelectorKind) -> Option<&str> {
        match kind {
            SelectorKind::Destination => self.destination.as_deref(),
            SelectorKind::Environment => self.environment.as_deref(),
            SelectorKind::Project => self.project.as_deref(),
            SelectorKind::Integration => self.integration.as_deref(),
        }
    }

    pub fn allowed_by(&self, policy: &[Selector]) -> bool {
        policy.is_empty()
            || policy
                .iter()
                .any(|s| self.get(s.kind).is_some_and(|v| s.matches(v)))
    }
}

impl Display for SecretUse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let parts: Vec<String> = SelectorKind::ALL
            .into_iter()
            .filter_map(|k| self.get(k).map(|v| format!("{}:{v}", k.as_str())))
            .collect();
        if parts.is_empty() {
            f.write_str("an unnamed use")
        } else {
            f.write_str(&parts.join(", "))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn policy(selectors: &[&str]) -> Vec<Selector> {
        normalise(&selectors.iter().map(|s| s.to_string()).collect::<Vec<_>>()).unwrap()
    }

    fn destination(name: &str, environment: &str, project: &str) -> SecretUse {
        SecretUse {
            destination: Some(name.into()),
            environment: Some(environment.into()),
            project: Some(project.into()),
            integration: None,
        }
    }

    #[test]
    fn an_empty_policy_allows_any_use() {
        assert!(SecretUse::default().allowed_by(&[]));
        assert!(destination("prod", "prod", "api").allowed_by(&[]));
    }

    #[test]
    fn a_use_is_allowed_when_any_selector_matches() {
        let p = policy(&["destination:prod-eu", "project:billing"]);
        assert!(destination("prod-eu", "prod", "api").allowed_by(&p));
        assert!(destination("dev", "dev", "billing").allowed_by(&p));
        assert!(!destination("dev", "dev", "api").allowed_by(&p));
    }

    #[test]
    fn a_star_matches_any_run_of_characters() {
        let s = Selector::parse("destination:prod-*").unwrap();
        assert!(s.matches("prod-eu"));
        assert!(s.matches("prod-"));
        assert!(!s.matches("dev-prod-eu"));
        let s = Selector::parse("environment:*prod*").unwrap();
        assert!(s.matches("prod"));
        assert!(s.matches("eu-prod-1"));
        assert!(!s.matches("dev"));
        assert!(Selector::parse("project:*").unwrap().matches("anything"));
        assert!(Selector::parse("project:a*c").unwrap().matches("abbbc"));
        assert!(!Selector::parse("project:a*c").unwrap().matches("abbbd"));
    }

    #[test]
    fn a_star_stays_within_one_path_segment_and_a_double_star_does_not() {
        let one = Selector::parse("destination:flux-dev/*").unwrap();
        assert!(one.matches("flux-dev/home"));
        assert!(!one.matches("flux-dev/home/001"));
        let any = Selector::parse("destination:flux-dev/**").unwrap();
        assert!(any.matches("flux-dev/home/001"));
        assert!(any.matches("flux-dev/"));
        assert!(!any.matches("flux-prod/home"));
        let exact = Selector::parse("destination:flux-dev/home/001").unwrap();
        assert!(exact.matches("flux-dev/home/001"));
        assert!(!Selector::parse("destination:*").unwrap().matches("a/b"));
        assert!(Selector::parse("destination:**").unwrap().matches("a/b"));
    }

    #[test]
    fn an_unknown_field_matches_no_selector_of_its_kind() {
        let p = policy(&["integration:*"]);
        assert!(!destination("prod", "prod", "api").allowed_by(&p));
        let p = policy(&["destination:*"]);
        let integration = SecretUse {
            integration: Some("0b9a".into()),
            ..Default::default()
        };
        assert!(!integration.allowed_by(&p));
    }

    #[test]
    fn a_policy_is_sorted_and_de_duplicated() {
        let p = policy(&["project:b", "destination:a", "project:b"]);
        let strings: Vec<String> = p.iter().map(ToString::to_string).collect();
        assert_eq!(strings, ["destination:a", "project:b"]);
    }

    #[test]
    fn malformed_selectors_are_refused() {
        for bad in [
            "",
            "prod",
            "team:prod",
            "destination:",
            "destination:has space",
            "destination:a\\b",
        ] {
            assert!(Selector::parse(bad).is_err(), "{bad} should be refused");
        }
        let too_many: Vec<String> = (0..=MAX_SELECTORS)
            .map(|i| format!("project:p{i}"))
            .collect();
        assert!(normalise(&too_many).is_err());
    }

    #[test]
    fn a_use_describes_what_it_knows() {
        assert_eq!(
            destination("prod", "production", "api").to_string(),
            "destination:prod, environment:production, project:api"
        );
        assert_eq!(SecretUse::default().to_string(), "an unnamed use");
    }
}
