use chrono::{DateTime, Utc};

/// The `policy_scripts` row: the version now current, and whether it is retired.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PolicyScriptRecord {
    pub organisation: String,
    pub name: String,
    pub version: u32,
    pub hash: String,
    pub status: String,
    pub published_at: DateTime<Utc>,
    pub published_by: String,
    pub retired_at: Option<DateTime<Utc>>,
    pub retired_by: Option<String>,
}

/// The `policy_script_versions` row: one past publish, kept so an evaluation can be explained.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PolicyScriptVersion {
    pub version: u32,
    pub hash: String,
    pub script: String,
    pub published_at: DateTime<Utc>,
    pub published_by: String,
}
