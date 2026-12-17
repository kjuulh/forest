mod grpc;

use forest_persistence::repositories::registry::{RegistryReads, SummaryRow};

use super::search_components::page_bounds;

#[derive(Clone)]
pub struct SearchPublicComponents {
    reads: RegistryReads,
}

impl SearchPublicComponents {
    pub fn new(reads: RegistryReads) -> Self {
        Self { reads }
    }

    pub async fn handle(
        &self,
        query: &str,
        organisation: &str,
        page: i32,
        page_size: i32,
    ) -> anyhow::Result<(Vec<SummaryRow>, i32)> {
        let (limit, offset) = page_bounds(page, page_size);
        self.reads
            .search_components(query, organisation, limit, offset, false, &[])
            .await
    }
}
