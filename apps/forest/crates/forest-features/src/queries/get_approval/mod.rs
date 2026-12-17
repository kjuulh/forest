mod grpc;

use forest_grpc_mapping::approvals::ResolveAuthor;
use forest_infrastructure::runtime::authorize::Authorizer;
use forest_persistence::repositories::approvals::{ApprovalRow, Approvals};

#[derive(Clone)]
pub struct GetApproval {
    rows: Approvals,
    auth: Authorizer,
    resolve_author: ResolveAuthor,
}

impl GetApproval {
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
        id: &str,
    ) -> anyhow::Result<Option<ApprovalRow>> {
        self.rows.get(organisation, id).await
    }
}
