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

/// A future merge fact is not the same as a known missing annotation field.
#[derive(Clone, Copy)]
pub enum MatchValue<'a> {
    Known(Option<&'a str>),
    Pending,
}

#[derive(Clone, Copy)]
pub struct MatchValues<'a> {
    pub branch: MatchValue<'a>,
    pub title: MatchValue<'a>,
    pub author: MatchValue<'a>,
    pub commit_message: MatchValue<'a>,
    pub source_type: MatchValue<'a>,
}

impl<'a> From<&'a AnnotationMatchData> for MatchValues<'a> {
    fn from(data: &'a AnnotationMatchData) -> Self {
        Self {
            branch: MatchValue::Known(data.branch.as_deref()),
            title: MatchValue::Known(Some(&data.title)),
            author: MatchValue::Known(data.author.as_deref()),
            commit_message: MatchValue::Known(data.commit_message.as_deref()),
            source_type: MatchValue::Known(data.source_type.as_deref()),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MatchField {
    Branch,
    Title,
    Author,
    CommitMessage,
    SourceType,
}

pub enum TriggerEvaluation {
    Matched,
    NotMatched(MatchField),
    Conditional(Vec<MatchField>),
    Invalid(MatchField, InvalidPattern),
}

/// Live annotation has no pending facts, and keeps its first-failure order
/// and exact invalid-pattern diagnostic contract.
pub fn matches_trigger(
    patterns: &TriggerPatterns,
    data: &AnnotationMatchData,
) -> (bool, Vec<InvalidPattern>) {
    match evaluate_trigger(patterns, data.into()) {
        TriggerEvaluation::Matched => (true, Vec::new()),
        TriggerEvaluation::Invalid(_, pattern) => (false, vec![pattern]),
        _ => (false, Vec::new()),
    }
}

/// A pending patterned field makes a result conditional only when no other
/// field rules it out. Pending fields must still have compilable patterns.
pub fn evaluate_trigger(patterns: &TriggerPatterns, values: MatchValues<'_>) -> TriggerEvaluation {
    let mut pending = Vec::new();
    for (field, pattern, value) in [
        (MatchField::Branch, &patterns.branch, values.branch),
        (MatchField::Title, &patterns.title, values.title),
        (MatchField::Author, &patterns.author, values.author),
        (
            MatchField::CommitMessage,
            &patterns.commit_message,
            values.commit_message,
        ),
        (
            MatchField::SourceType,
            &patterns.source_type,
            values.source_type,
        ),
    ] {
        match check_pattern(pattern.as_deref(), value) {
            Ok(FieldOutcome::Match) => {}
            Ok(FieldOutcome::Pending) => pending.push(field),
            Ok(FieldOutcome::Miss) => return TriggerEvaluation::NotMatched(field),
            Err(invalid) => return TriggerEvaluation::Invalid(field, invalid),
        }
    }
    if pending.is_empty() {
        TriggerEvaluation::Matched
    } else {
        TriggerEvaluation::Conditional(pending)
    }
}

enum FieldOutcome {
    Match,
    Miss,
    Pending,
}

/// An absent pattern matches anything; known absence is a definite miss. In
/// both modes a missing known value short-circuits without compiling.
fn check_pattern(
    pattern: Option<&str>,
    value: MatchValue<'_>,
) -> Result<FieldOutcome, InvalidPattern> {
    let Some(pattern) = pattern else {
        return Ok(FieldOutcome::Match);
    };
    if matches!(value, MatchValue::Known(None)) {
        return Ok(FieldOutcome::Miss);
    }
    let regex = Regex::new(pattern).map_err(|error| InvalidPattern {
        pattern: pattern.into(),
        error: error.to_string(),
    })?;
    Ok(match value {
        MatchValue::Known(Some(value)) if regex.is_match(value) => FieldOutcome::Match,
        MatchValue::Known(_) => FieldOutcome::Miss,
        MatchValue::Pending => FieldOutcome::Pending,
    })
}
