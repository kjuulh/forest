use regex::Regex;

use super::TriggerPatterns;

/// What a release annotation offers a trigger's patterns.
pub struct AnnotationMatchData {
    pub branch: Option<String>,
    pub title: String,
    pub author: Option<String>,
    pub commit_message: Option<String>,
    pub source_type: Option<String>,
}

/// A trigger that matched, as the annotation path needs it: where to release to, and the two flags
/// that change how.
pub struct TriggerMatch {
    pub trigger_name: String,
    pub target_environments: Vec<String>,
    pub target_destinations: Vec<String>,
    pub force_release: bool,
    pub use_pipeline: bool,
}

/// A stored pattern that does not compile, and `regex`'s own words for why. The write path refuses
/// one, so only a row that arrived another way produces this; the caller logs it, because the domain
/// logs nothing.
pub struct InvalidPattern {
    pub pattern: String,
    pub error: String,
}

/// Whether the annotation matches, and the stored patterns that did not compile while it was decided.
///
/// Fields are decided in order and the first failure ends the decision, as the store's `&&` chain
/// always did, so the list holds at most one: the pattern a reader has to fix first.
pub fn matches_trigger(
    patterns: &TriggerPatterns,
    data: &AnnotationMatchData,
) -> (bool, Vec<InvalidPattern>) {
    for (pattern, value) in [
        (&patterns.branch, data.branch.as_deref()),
        (&patterns.title, Some(data.title.as_str())),
        (&patterns.author, data.author.as_deref()),
        (&patterns.commit_message, data.commit_message.as_deref()),
        (&patterns.source_type, data.source_type.as_deref()),
    ] {
        match check_pattern(pattern, value) {
            Ok(true) => {}
            Ok(false) => return (false, Vec::new()),
            Err(invalid) => return (false, vec![invalid]),
        }
    }
    (true, Vec::new())
}

/// An absent pattern matches anything; a pattern with nothing to match against does not.
fn check_pattern(pattern: &Option<String>, value: Option<&str>) -> Result<bool, InvalidPattern> {
    match (pattern, value) {
        (None, _) => Ok(true),
        (Some(_), None) => Ok(false),
        (Some(p), Some(v)) => match Regex::new(p) {
            Ok(re) => Ok(re.is_match(v)),
            Err(e) => Err(InvalidPattern {
                pattern: p.clone(),
                error: e.to_string(),
            }),
        },
    }
}
