use chrono::{DateTime, Utc};

pub struct ComponentVersion {
    pub id: String,
    pub name: String,
    pub organisation: String,
    pub version: String,
}

pub struct ComponentVersionInfo {
    pub version: String,
    pub protocol_version: String,
    pub kind: String,
    pub platforms: Vec<String>,
    pub created_at: String,
}

#[derive(Debug, Clone)]
pub struct OrgToolRow {
    pub organisation: String,
    pub name: String,
    pub latest_version: String,
    pub shape: String,
    pub tool: Option<ToolFacetRow>,
    pub upstream_host: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ToolFacetRow {
    pub name: String,
    pub argv_passthrough: bool,
    pub description: Option<String>,
}

pub struct FileComponent {
    pub organisation: String,
    pub name: String,
    pub version: String,
}

pub struct DetailMetadata {
    pub visibility: String,
    pub shape: String,
    pub kind: String,
}

pub struct SummaryRow {
    pub organisation: String,
    pub name: String,
    pub version: String,
    pub kind: String,
    pub shape: String,
    pub manifest_json: String,
    pub created: DateTime<Utc>,
    pub updated: DateTime<Utc>,
    pub version_count: i64,
    pub visibility: String,
}

#[derive(Debug, Clone, Copy)]
pub struct BinaryId<'a> {
    pub organisation: &'a str,
    pub name: &'a str,
    pub version: &'a str,
    pub os: &'a str,
    pub arch: &'a str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinaryRange {
    Whole,
    Bytes { offset: u64, length: u64 },
}

impl BinaryRange {
    pub fn clamp_to(self, size: u64) -> Option<Self> {
        match self {
            Self::Whole => Some(Self::Whole),
            Self::Bytes { offset: 0, .. } if size == 0 => Some(Self::Whole),
            Self::Bytes { offset, length } if length > 0 && offset < size => Some(Self::Bytes {
                offset,
                length: length.min(size - offset),
            }),
            Self::Bytes { .. } => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BinaryArtifact {
    pub sha256: String,
    pub size_bytes: u64,
}
