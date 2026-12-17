use forest_grpc_interface::{
    CreateOrgRuleSetRequest, CreateOrgRuleSetResponse, DeleteOrgRuleSetRequest,
    DeleteOrgRuleSetResponse, ListOrgRuleSetsRequest, ListOrgRuleSetsResponse,
    UpdateOrgRuleSetRequest, UpdateOrgRuleSetResponse,
    org_rule_set_service_server::OrgRuleSetService,
};
use tonic::{Request, Response, Status};

use crate::state::OrgRuleFeatures;

pub(crate) struct OrgRulesServer {
    pub features: OrgRuleFeatures,
}

#[async_trait::async_trait]
impl OrgRuleSetService for OrgRulesServer {
    async fn create_org_rule_set(
        &self,
        request: Request<CreateOrgRuleSetRequest>,
    ) -> Result<Response<CreateOrgRuleSetResponse>, Status> {
        self.features.create.grpc(request).await
    }

    async fn update_org_rule_set(
        &self,
        request: Request<UpdateOrgRuleSetRequest>,
    ) -> Result<Response<UpdateOrgRuleSetResponse>, Status> {
        self.features.update.grpc(request).await
    }

    async fn delete_org_rule_set(
        &self,
        request: Request<DeleteOrgRuleSetRequest>,
    ) -> Result<Response<DeleteOrgRuleSetResponse>, Status> {
        self.features.delete.grpc(request).await
    }

    async fn list_org_rule_sets(
        &self,
        request: Request<ListOrgRuleSetsRequest>,
    ) -> Result<Response<ListOrgRuleSetsResponse>, Status> {
        self.features.list.grpc(request).await
    }
}
