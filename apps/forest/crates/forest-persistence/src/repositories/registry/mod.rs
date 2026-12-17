mod details;
mod downloads;
mod error;
mod postgres;
mod records;
mod search;
mod tools;
mod versions;

pub use error::DownloadBinaryError;
pub use postgres::PgRegistryReads;
pub use records::{
    BinaryArtifact, BinaryId, BinaryRange, ComponentVersion, ComponentVersionInfo, DetailMetadata,
    FileComponent, OrgToolRow, SummaryRow, ToolFacetRow,
};
pub use tools::{external_tool_upstream_host, tool_facet};

use std::sync::Arc;

use anyhow::Result;
use async_trait::async_trait;
use uuid::Uuid;

#[async_trait]
pub trait RegistryReadModel: Send + Sync {
    async fn get_component(
        &self,
        name: &str,
        organisation: &str,
    ) -> Result<Option<ComponentVersion>>;

    async fn get_component_version(
        &self,
        name: &str,
        organisation: &str,
        version: &str,
    ) -> Result<Option<ComponentVersion>>;

    async fn get_manifest(
        &self,
        organisation: &str,
        name: &str,
        version: &str,
    ) -> Result<Option<String>>;

    async fn list_versions(
        &self,
        organisation: &str,
        name: &str,
    ) -> Result<Vec<ComponentVersionInfo>>;

    async fn list_org_tools(&self, organisation: &str) -> Result<Vec<OrgToolRow>>;

    async fn get_component_files_identity(&self, id: Uuid) -> Result<Option<(String, String)>>;

    async fn file_component(&self, id: Uuid) -> Result<Option<FileComponent>>;

    async fn file_paths(&self, id: Uuid) -> Result<Vec<String>>;

    async fn binary(&self, id: &BinaryId<'_>) -> Result<Option<(Option<String>, String, i64)>>;

    async fn detail_metadata(
        &self,
        organisation: &str,
        name: &str,
        version: &str,
    ) -> DetailMetadata;

    async fn readme_path(
        &self,
        organisation: &str,
        name: &str,
        version: &str,
    ) -> Result<Option<String>>;

    async fn search_components(
        &self,
        query: &str,
        organisation_filter: &str,
        limit: i64,
        offset: i64,
        see_all: bool,
        member_orgs: &[String],
    ) -> Result<(Vec<SummaryRow>, i32)>;

    async fn user_member_orgs(&self, user_id: Uuid) -> Vec<String>;

    async fn app_member_orgs(&self, organisation_id: Uuid) -> Vec<String>;
}

#[derive(Clone)]
pub struct RegistryReads(Arc<dyn RegistryReadModel>);

impl RegistryReads {
    pub fn new(read_model: impl RegistryReadModel + 'static) -> Self {
        Self(Arc::new(read_model))
    }

    pub async fn get_component(
        &self,
        name: &str,
        organisation: &str,
    ) -> Result<Option<ComponentVersion>> {
        self.0.get_component(name, organisation).await
    }

    pub async fn get_component_version(
        &self,
        name: &str,
        organisation: &str,
        version: &str,
    ) -> Result<Option<ComponentVersion>> {
        self.0
            .get_component_version(name, organisation, version)
            .await
    }

    pub async fn get_manifest(
        &self,
        organisation: &str,
        name: &str,
        version: &str,
    ) -> Result<Option<String>> {
        self.0.get_manifest(organisation, name, version).await
    }

    pub async fn list_versions(
        &self,
        organisation: &str,
        name: &str,
    ) -> Result<Vec<ComponentVersionInfo>> {
        self.0.list_versions(organisation, name).await
    }

    pub async fn list_org_tools(&self, organisation: &str) -> Result<Vec<OrgToolRow>> {
        self.0.list_org_tools(organisation).await
    }

    pub async fn get_component_files_identity(&self, id: Uuid) -> Result<Option<(String, String)>> {
        self.0.get_component_files_identity(id).await
    }

    pub async fn file_component(&self, id: Uuid) -> Result<Option<FileComponent>> {
        self.0.file_component(id).await
    }

    pub async fn file_paths(&self, id: Uuid) -> Result<Vec<String>> {
        self.0.file_paths(id).await
    }

    pub async fn binary(&self, id: &BinaryId<'_>) -> Result<Option<(Option<String>, String, i64)>> {
        self.0.binary(id).await
    }

    pub async fn detail_metadata(
        &self,
        organisation: &str,
        name: &str,
        version: &str,
    ) -> DetailMetadata {
        self.0.detail_metadata(organisation, name, version).await
    }

    pub async fn readme_path(
        &self,
        organisation: &str,
        name: &str,
        version: &str,
    ) -> Result<Option<String>> {
        self.0.readme_path(organisation, name, version).await
    }

    pub async fn search_components(
        &self,
        query: &str,
        organisation_filter: &str,
        limit: i64,
        offset: i64,
        see_all: bool,
        member_orgs: &[String],
    ) -> Result<(Vec<SummaryRow>, i32)> {
        self.0
            .search_components(
                query,
                organisation_filter,
                limit,
                offset,
                see_all,
                member_orgs,
            )
            .await
    }

    pub async fn user_member_orgs(&self, user_id: Uuid) -> Vec<String> {
        self.0.user_member_orgs(user_id).await
    }

    pub async fn app_member_orgs(&self, organisation_id: Uuid) -> Vec<String> {
        self.0.app_member_orgs(organisation_id).await
    }
}
