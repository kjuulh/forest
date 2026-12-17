pub struct NewArtifactFile<'a> {
    pub name: &'a str,
    pub content: &'a str,
    pub env: &'a str,
    pub destination: &'a str,
    pub category: &'a str,
}

pub struct ArtifactPath {
    pub file_name: String,
    pub env: String,
    pub destination: String,
}

pub struct ArtifactFileMetadata {
    pub file_name: String,
    pub category: String,
    pub env: String,
    pub destination: String,
}

pub struct ArtifactFileEntry {
    pub file_name: String,
    pub category: String,
    pub env: String,
    pub destination: String,
    pub content: String,
}

pub struct StagedDeploymentFile {
    pub file_name: String,
    pub env: String,
    pub destination: String,
    pub content: Option<String>,
}
