use forest_grpc_interface::{ListOrgToolsRequest, OrgToolEntry};
use forest_grpc_mapping::registry as wire;
use futures::Stream;
use std::pin::Pin;
use tonic::{Request, Response, Status};

pub type ListOrgToolsStream = Pin<Box<dyn Stream<Item = Result<OrgToolEntry, Status>> + Send>>;

use super::ListOrgTools;

impl ListOrgTools {
    pub async fn grpc(
        &self,
        request: Request<ListOrgToolsRequest>,
    ) -> Result<Response<ListOrgToolsStream>, Status> {
        let actor = self.auth.actor(request.extensions())?;
        let req = request.into_inner();
        self.auth
            .require_org_read(&actor, &req.organisation)
            .await?;

        let out = self.handle(&req.organisation).await
            .inspect_err(|e| tracing::warn!(target: "forest_server::grpc::registry", "list_org_tools failed: {e:#}"))
            .map_err(wire::internal_status)?;
        let stream = futures::stream::iter(out.into_iter().map(|row| Ok(wire::org_tool(row))));
        Ok(Response::new(Box::pin(stream)))
    }
}
