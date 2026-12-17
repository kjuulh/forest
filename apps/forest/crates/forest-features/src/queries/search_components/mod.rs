mod grpc;

use forest_domain::identity::Actor;
use forest_infrastructure::runtime::authorize::Authorizer;
use forest_persistence::repositories::registry::{RegistryReads, SummaryRow};

#[derive(Clone)]
pub struct SearchComponents {
    reads: RegistryReads,
    auth: Authorizer,
}

impl SearchComponents {
    pub fn new(reads: RegistryReads, auth: Authorizer) -> Self {
        Self { reads, auth }
    }

    pub async fn handle(
        &self,
        actor: Option<&Actor>,
        query: &str,
        organisation: &str,
        page: i32,
        page_size: i32,
    ) -> anyhow::Result<(Vec<SummaryRow>, i32)> {
        let member_orgs = match actor {
            None | Some(Actor::ServiceAccount { .. }) => vec![],
            Some(Actor::User { user_id }) => self.reads.user_member_orgs(*user_id).await,
            Some(Actor::App {
                organisation_id, ..
            }) => self.reads.app_member_orgs(*organisation_id).await,
        };
        let see_all = matches!(actor, Some(Actor::ServiceAccount { .. }));
        let (limit, offset) = page_bounds(page, page_size);
        self.reads
            .search_components(query, organisation, limit, offset, see_all, &member_orgs)
            .await
    }
}

pub(super) fn page_bounds(page: i32, page_size: i32) -> (i64, i64) {
    let page = i64::from(page.max(0));
    let limit = i64::from(page_size.clamp(1, 100));
    (limit, page * limit)
}
