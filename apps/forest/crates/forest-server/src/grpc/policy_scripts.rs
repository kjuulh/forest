//! The tonic service: one delegating line per RPC. The work lives in `forest-features`, and the
//! feature group is built once, where the service is mounted.

use forest_grpc_interface::{
    GetPolicyScriptRequest, GetPolicyScriptResponse, ListPolicyScriptsRequest,
    ListPolicyScriptsResponse, PublishPolicyScriptRequest, PublishPolicyScriptResponse,
    RetirePolicyScriptRequest, RetirePolicyScriptResponse,
    policy_script_service_server::PolicyScriptService,
};
use tonic::{Request, Response, Status};

use crate::state::PolicyScriptFeatures;

pub struct PolicyScriptsServer {
    pub features: PolicyScriptFeatures,
}

#[async_trait::async_trait]
impl PolicyScriptService for PolicyScriptsServer {
    async fn publish_policy_script(
        &self,
        request: Request<PublishPolicyScriptRequest>,
    ) -> Result<Response<PublishPolicyScriptResponse>, Status> {
        self.features.publish.grpc(request).await
    }

    async fn retire_policy_script(
        &self,
        request: Request<RetirePolicyScriptRequest>,
    ) -> Result<Response<RetirePolicyScriptResponse>, Status> {
        self.features.retire.grpc(request).await
    }

    async fn list_policy_scripts(
        &self,
        request: Request<ListPolicyScriptsRequest>,
    ) -> Result<Response<ListPolicyScriptsResponse>, Status> {
        self.features.list.grpc(request).await
    }

    async fn get_policy_script(
        &self,
        request: Request<GetPolicyScriptRequest>,
    ) -> Result<Response<GetPolicyScriptResponse>, Status> {
        self.features.get.grpc(request).await
    }
}
