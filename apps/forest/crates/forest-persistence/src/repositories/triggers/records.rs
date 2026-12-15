use chrono::{DateTime, Utc};
use forest_domain::triggers::{TriggerMatch, TriggerPatterns};
use uuid::Uuid;

/// The `triggers` row: the patterns a release annotation is matched against, and where a match
/// releases to.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct TriggerRecord {
    pub id: Uuid,
    pub project_id: Uuid,
    pub name: String,
    pub enabled: bool,
    pub branch_pattern: Option<String>,
    pub title_pattern: Option<String>,
    pub author_pattern: Option<String>,
    pub commit_message_pattern: Option<String>,
    pub source_type_pattern: Option<String>,
    pub target_environments: Vec<String>,
    pub target_destinations: Vec<String>,
    pub force_release: bool,
    pub use_pipeline: bool,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl TriggerRecord {
    pub fn into_match_parts(self) -> (TriggerPatterns, TriggerMatch) {
        let patterns = TriggerPatterns {
            branch: self.branch_pattern,
            title: self.title_pattern,
            author: self.author_pattern,
            commit_message: self.commit_message_pattern,
            source_type: self.source_type_pattern,
        };
        let targets = TriggerMatch {
            trigger_name: self.name,
            target_environments: self.target_environments,
            target_destinations: self.target_destinations,
            force_release: self.force_release,
            use_pipeline: self.use_pipeline,
        };
        (patterns, targets)
    }
}
