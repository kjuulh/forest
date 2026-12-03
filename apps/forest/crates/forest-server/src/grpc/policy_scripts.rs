use forest_grpc_interface::{policy_script_service_server::PolicyScriptService, *};
use tonic::{Request, Response, Status};

use crate::{
    grpc::{authorize, secrets::actor_label},
    services::policy_scripts::{PolicyScriptRecord, PolicyScriptStoreError, PolicyScripts},
    state::State,
};

pub struct PolicyScriptsServer {
    pub state: State,
}

impl PolicyScriptsServer {
    fn store(&self) -> PolicyScripts {
        PolicyScripts::new(self.state.db.clone(), self.state.event_store.clone())
    }
}

fn to_status(e: PolicyScriptStoreError) -> Status {
    match e {
        PolicyScriptStoreError::Invalid(m) => Status::invalid_argument(m),
        PolicyScriptStoreError::NotFound(_) => Status::not_found(e.to_string()),
        PolicyScriptStoreError::Conflict => Status::aborted(e.to_string()),
        PolicyScriptStoreError::Internal(e) => {
            tracing::error!("policy scripts: {e:#}");
            Status::internal("policy script store failure")
        }
    }
}

fn to_proto(r: PolicyScriptRecord) -> forest_grpc_interface::PolicyScript {
    forest_grpc_interface::PolicyScript {
        organisation: r.organisation,
        name: r.name,
        version: r.version,
        hash: r.hash,
        status: r.status,
        published_at: r.published_at.to_rfc3339(),
        published_by: r.published_by,
        retired_at: r.retired_at.map(|t| t.to_rfc3339()).unwrap_or_default(),
        retired_by: r.retired_by.unwrap_or_default(),
    }
}

#[async_trait::async_trait]
impl PolicyScriptService for PolicyScriptsServer {
    async fn publish_policy_script(
        &self,
        request: Request<PublishPolicyScriptRequest>,
    ) -> Result<Response<PublishPolicyScriptResponse>, Status> {
        let actor = authorize::extract_actor(&request)?;
        let req = request.into_inner();
        authorize::require_policy_admin(&self.state.db, &actor, &req.organisation).await?;

        let by = actor_label(&self.state.db, &actor).await;
        let published = self
            .store()
            .publish(&req.organisation, &req.name, &req.script, &by)
            .await
            .map_err(to_status)?;

        Ok(Response::new(PublishPolicyScriptResponse {
            version: published.version,
            hash: published.hash,
            published: published.published,
        }))
    }

    async fn retire_policy_script(
        &self,
        request: Request<RetirePolicyScriptRequest>,
    ) -> Result<Response<RetirePolicyScriptResponse>, Status> {
        let actor = authorize::extract_actor(&request)?;
        let req = request.into_inner();
        authorize::require_policy_admin(&self.state.db, &actor, &req.organisation).await?;

        let by = actor_label(&self.state.db, &actor).await;
        let retired = self
            .store()
            .retire(&req.organisation, &req.name, &by)
            .await
            .map_err(to_status)?;

        Ok(Response::new(RetirePolicyScriptResponse {
            policy_script: Some(to_proto(retired)),
        }))
    }

    async fn list_policy_scripts(
        &self,
        request: Request<ListPolicyScriptsRequest>,
    ) -> Result<Response<ListPolicyScriptsResponse>, Status> {
        let actor = authorize::extract_actor(&request)?;
        let req = request.into_inner();
        authorize::require_org_access(
            &self.state.db,
            &actor,
            &req.organisation,
            authorize::OrgRole::Member,
        )
        .await?;

        let scripts = self
            .store()
            .list(&req.organisation)
            .await
            .map_err(to_status)?;

        Ok(Response::new(ListPolicyScriptsResponse {
            policy_scripts: scripts.into_iter().map(to_proto).collect(),
        }))
    }

    async fn get_policy_script(
        &self,
        request: Request<GetPolicyScriptRequest>,
    ) -> Result<Response<GetPolicyScriptResponse>, Status> {
        let actor = authorize::extract_actor(&request)?;
        let req = request.into_inner();
        authorize::require_org_access(
            &self.state.db,
            &actor,
            &req.organisation,
            authorize::OrgRole::Member,
        )
        .await?;

        let store = self.store();
        let not_found = |what: String| to_status(PolicyScriptStoreError::NotFound(what));
        let script = store
            .get(&req.organisation, &req.name)
            .await
            .map_err(to_status)?
            .ok_or_else(|| not_found(format!("policy script '{}'", req.name)))?;
        let wanted = req.version.unwrap_or(script.version);
        let version = store
            .version(&req.organisation, &req.name, wanted)
            .await
            .map_err(to_status)?
            .ok_or_else(|| {
                not_found(format!("version {wanted} of policy script '{}'", req.name))
            })?;

        Ok(Response::new(GetPolicyScriptResponse {
            version: Some(PolicyScriptVersion {
                organisation: script.organisation.clone(),
                name: script.name.clone(),
                version: version.version,
                hash: version.hash,
                script: version.script,
                published_at: version.published_at.to_rfc3339(),
                published_by: version.published_by,
            }),
            policy_script: Some(to_proto(script)),
        }))
    }
}
