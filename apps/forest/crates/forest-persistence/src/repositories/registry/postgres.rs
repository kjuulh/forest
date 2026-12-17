use anyhow::Result;
use async_trait::async_trait;
use sqlx::PgPool;
use uuid::Uuid;

use super::{
    BinaryId, ComponentVersion, ComponentVersionInfo, DetailMetadata, FileComponent, OrgToolRow,
    RegistryReadModel, SummaryRow, details, downloads, search, tools, versions,
};

pub struct PgRegistryReads(PgPool);

impl PgRegistryReads {
    pub fn new(pool: PgPool) -> Self {
        Self(pool)
    }
}

#[async_trait]
impl RegistryReadModel for PgRegistryReads {
    async fn get_component(
        &self,
        name: &str,
        organisation: &str,
    ) -> Result<Option<ComponentVersion>> {
        versions::get_component(&self.0, name, organisation).await
    }

    async fn get_component_version(
        &self,
        name: &str,
        organisation: &str,
        version: &str,
    ) -> Result<Option<ComponentVersion>> {
        versions::get_component_version(&self.0, name, organisation, version).await
    }

    async fn get_manifest(
        &self,
        organisation: &str,
        name: &str,
        version: &str,
    ) -> Result<Option<String>> {
        versions::get_manifest(&self.0, organisation, name, version).await
    }

    async fn list_versions(
        &self,
        organisation: &str,
        name: &str,
    ) -> Result<Vec<ComponentVersionInfo>> {
        versions::list_versions(&self.0, organisation, name).await
    }

    async fn list_org_tools(&self, organisation: &str) -> Result<Vec<OrgToolRow>> {
        tools::list_org_tools(&self.0, organisation).await
    }

    async fn get_component_files_identity(&self, id: Uuid) -> Result<Option<(String, String)>> {
        downloads::get_component_files_identity(&self.0, id).await
    }

    async fn file_component(&self, id: Uuid) -> Result<Option<FileComponent>> {
        downloads::file_component(&self.0, id).await
    }

    async fn file_paths(&self, id: Uuid) -> Result<Vec<String>> {
        downloads::file_paths(&self.0, id).await
    }

    async fn binary(&self, id: &BinaryId<'_>) -> Result<Option<(Option<String>, String, i64)>> {
        downloads::binary(&self.0, id).await
    }

    async fn detail_metadata(
        &self,
        organisation: &str,
        name: &str,
        version: &str,
    ) -> DetailMetadata {
        details::detail_metadata(&self.0, organisation, name, version).await
    }

    async fn readme_path(
        &self,
        organisation: &str,
        name: &str,
        version: &str,
    ) -> Result<Option<String>> {
        details::readme_path(&self.0, organisation, name, version).await
    }

    async fn search_components(
        &self,
        query: &str,
        organisation_filter: &str,
        limit: i64,
        offset: i64,
        see_all: bool,
        member_orgs: &[String],
    ) -> Result<(Vec<SummaryRow>, i32)> {
        search::search_components(
            &self.0,
            query,
            organisation_filter,
            limit,
            offset,
            see_all,
            member_orgs,
        )
        .await
    }

    async fn user_member_orgs(&self, user_id: Uuid) -> Vec<String> {
        search::user_member_orgs(&self.0, user_id).await
    }

    async fn app_member_orgs(&self, organisation_id: Uuid) -> Vec<String> {
        search::app_member_orgs(&self.0, organisation_id).await
    }
}
