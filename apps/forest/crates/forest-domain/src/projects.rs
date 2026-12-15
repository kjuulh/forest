use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Debug, Clone)]
pub struct ProjectRecord {
    pub id: Uuid,
    pub organisation: String,
    pub project: String,
    pub readme: String,
    pub description: String,
    pub metadata: ProjectMetadata,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectMetadata {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub git_url: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub homepage: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub docs_url: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub support_url: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub domain: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub owner: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
}

impl ProjectMetadata {
    pub fn is_empty(&self) -> bool {
        self.git_url.is_empty()
            && self.homepage.is_empty()
            && self.docs_url.is_empty()
            && self.support_url.is_empty()
            && self.domain.is_empty()
            && self.owner.is_empty()
            && self.tags.is_empty()
    }

    pub fn validate(&self) -> Result<(), ProjectFieldTooLong> {
        let fields = [
            ("metadata.git_url", &self.git_url, 512),
            ("metadata.homepage", &self.homepage, 512),
            ("metadata.docs_url", &self.docs_url, 512),
            ("metadata.support_url", &self.support_url, 512),
            ("metadata.domain", &self.domain, 256),
            ("metadata.owner", &self.owner, 256),
        ];
        for (field, value, max) in fields {
            check_length(field, value.chars().count(), max, "chars")?;
        }
        for tag in &self.tags {
            check_length("metadata.tags[]", tag.chars().count(), 256, "chars")?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProjectVisibility {
    Public,
    Private,
}

impl ProjectVisibility {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "public" => Some(Self::Public),
            "private" => Some(Self::Private),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Public => "public",
            Self::Private => "private",
        }
    }
}

pub struct ProjectFieldUpdate<'a> {
    pub readme: Option<&'a str>,
    pub description: Option<&'a str>,
    pub metadata: Option<ProjectMetadata>,
    pub visibility: Option<ProjectVisibility>,
}

impl ProjectFieldUpdate<'_> {
    pub fn validate(&self) -> Result<(), ProjectFieldTooLong> {
        if let Some(readme) = self.readme {
            check_length("readme", readme.len(), 64 * 1024, "bytes")?;
        }
        if let Some(description) = self.description {
            check_length("description", description.chars().count(), 4096, "chars")?;
        }
        if let Some(metadata) = &self.metadata {
            metadata.validate()?;
        }
        Ok(())
    }
}

#[derive(Debug, thiserror::Error)]
#[error("{field} exceeds {max} {unit} ({actual} actual)")]
pub struct ProjectFieldTooLong {
    field: &'static str,
    actual: usize,
    max: usize,
    unit: &'static str,
}

fn check_length(
    field: &'static str,
    actual: usize,
    max: usize,
    unit: &'static str,
) -> Result<(), ProjectFieldTooLong> {
    if actual > max {
        return Err(ProjectFieldTooLong {
            field,
            actual,
            max,
            unit,
        });
    }
    Ok(())
}
