use forest_grpc_interface::{secret_service_server::SecretService, *};
use tonic::{Request, Response, Status};

use crate::{
    actor::Actor,
    grpc::authorize,
    secrets::{SecretError, SecretMetadata},
    state::State,
};

pub struct SecretsServer {
    pub state: State,
}

fn to_status(e: SecretError) -> Status {
    match e {
        SecretError::NotConfigured => Status::failed_precondition(e.to_string()),
        SecretError::Invalid(m) => Status::invalid_argument(m),
        SecretError::NotFound(_) => Status::not_found(e.to_string()),
        SecretError::Conflict => Status::aborted(e.to_string()),
        SecretError::Internal(e) => {
            tracing::error!("secret store: {e:#}");
            Status::internal("secret store failure")
        }
    }
}

fn to_proto(m: SecretMetadata) -> OrgSecret {
    OrgSecret {
        organisation: m.organisation,
        name: m.name,
        version: m.version,
        created_at: m.created_at.to_rfc3339(),
        updated_at: m.updated_at.to_rfc3339(),
        updated_by: m.updated_by,
    }
}

impl SecretsServer {
    async fn actor_label(&self, actor: &Actor) -> String {
        match actor {
            Actor::User { user_id } => {
                sqlx::query_scalar!("SELECT username FROM users WHERE id = $1", user_id)
                    .fetch_optional(&self.state.db)
                    .await
                    .ok()
                    .flatten()
                    .unwrap_or_else(|| format!("user:{user_id}"))
            }
            Actor::App { app_id, .. } => format!("app:{app_id}"),
            Actor::ServiceAccount { .. } => "service-account".to_string(),
        }
    }
}

#[async_trait::async_trait]
impl SecretService for SecretsServer {
    async fn set_secret(
        &self,
        request: Request<SetSecretRequest>,
    ) -> Result<Response<SetSecretResponse>, Status> {
        let actor = authorize::extract_actor(&request)?;
        let req = request.into_inner();
        authorize::require_org_access(
            &self.state.db,
            &actor,
            &req.organisation,
            authorize::OrgRole::Admin,
        )
        .await?;

        let by = self.actor_label(&actor).await;
        let secret = self
            .state
            .secret_store
            .set(&req.organisation, &req.name, &req.value, &by)
            .await
            .map_err(to_status)?;

        Ok(Response::new(SetSecretResponse {
            secret: Some(to_proto(secret)),
        }))
    }

    async fn list_secrets(
        &self,
        request: Request<ListSecretsRequest>,
    ) -> Result<Response<ListSecretsResponse>, Status> {
        let actor = authorize::extract_actor(&request)?;
        let req = request.into_inner();
        authorize::require_org_access(
            &self.state.db,
            &actor,
            &req.organisation,
            authorize::OrgRole::Member,
        )
        .await?;

        let secrets = self
            .state
            .secret_store
            .list(&req.organisation)
            .await
            .map_err(to_status)?;

        Ok(Response::new(ListSecretsResponse {
            secrets: secrets.into_iter().map(to_proto).collect(),
        }))
    }

    async fn delete_secret(
        &self,
        request: Request<DeleteSecretRequest>,
    ) -> Result<Response<DeleteSecretResponse>, Status> {
        let actor = authorize::extract_actor(&request)?;
        let req = request.into_inner();
        authorize::require_org_access(
            &self.state.db,
            &actor,
            &req.organisation,
            authorize::OrgRole::Admin,
        )
        .await?;

        let by = self.actor_label(&actor).await;
        self.state
            .secret_store
            .delete(&req.organisation, &req.name, &by)
            .await
            .map_err(to_status)?;

        Ok(Response::new(DeleteSecretResponse {}))
    }

    async fn resolve_secret(
        &self,
        request: Request<ResolveSecretRequest>,
    ) -> Result<Response<ResolveSecretResponse>, Status> {
        let _actor = authorize::unauthenticated_actor(&request)
            .require_authenticated()?
            .require_service_account()?;
        let req = request.into_inner();
        if req.purpose.trim().is_empty() {
            return Err(Status::invalid_argument("purpose is required"));
        }

        let resolved = self
            .state
            .secret_store
            .resolve(&req.organisation, &req.name, &req.purpose)
            .await
            .map_err(to_status)?;

        Ok(Response::new(ResolveSecretResponse {
            value: resolved.value.to_string(),
            version: resolved.version,
        }))
    }
}
