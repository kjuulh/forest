mod grpc;

use forest_grpc_mapping::approvals::ResolveAuthor;
use forest_infrastructure::runtime::authorize::Authorizer;
use forest_persistence::repositories::approvals::{ApprovalRow, Approvals, Filter};

#[derive(Clone)]
pub struct ListApprovals {
    rows: Approvals,
    auth: Authorizer,
    resolve_author: ResolveAuthor,
}

impl ListApprovals {
    pub fn new(rows: Approvals, auth: Authorizer, resolve_author: ResolveAuthor) -> Self {
        Self {
            rows,
            auth,
            resolve_author,
        }
    }

    pub async fn handle(
        &self,
        organisation: &str,
        filter: Filter,
    ) -> anyhow::Result<Vec<ApprovalRow>> {
        self.rows.list(organisation, filter).await
    }
}
