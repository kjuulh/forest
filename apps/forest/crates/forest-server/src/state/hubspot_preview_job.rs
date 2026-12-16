use std::sync::Arc;

use forest_features::sagas::hubspot_preview_job::{Admission, Approval, Source};

use super::State;

pub trait HubspotPreviewJobState {
    /// Call only from the private, operator-approved preview controller.
    /// The source adapter has no access to the state or reader credential.
    fn hubspot_preview_job(&self, approval: Approval, source: Arc<dyn Source>) -> Admission;
}

impl HubspotPreviewJobState for State {
    fn hubspot_preview_job(&self, approval: Approval, source: Arc<dyn Source>) -> Admission {
        Admission::new(
            approval,
            self.db.clone(),
            source,
            Arc::new(self.secret_store.clone()),
        )
    }
}
