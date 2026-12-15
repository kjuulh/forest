use std::collections::HashMap;

use chrono::Utc;
use forest_grpc_interface::{secret_service_server::SecretService, *};
use forest_models::secret_policy::SecretUse;
use tonic::{Request, Response, Status};

use forest_persistence::repositories::actor_labels::{ActorLabels, PgActorLabels};

use crate::{
    actor::Actor,
    grpc::authorize,
    secrets::{self, SecretError, SecretMetadata, SecretSettings},
    state::State,
};

pub struct SecretsServer {
    pub state: State,
}

pub(crate) fn to_status(e: SecretError) -> Status {
    match e {
        SecretError::NotConfigured => Status::failed_precondition(e.to_string()),
        SecretError::Invalid(m) => Status::invalid_argument(m),
        SecretError::NotFound(_) => Status::not_found(e.to_string()),
        SecretError::Conflict => Status::aborted(e.to_string()),
        SecretError::Denied { .. } => Status::permission_denied(e.to_string()),
        SecretError::Disabled { .. } => Status::failed_precondition(e.to_string()),
        SecretError::Internal(e) => {
            // Database and provider error text can contain bound data or request details.
            let db_error = e
                .chain()
                .find_map(|cause| cause.downcast_ref::<sqlx::Error>());
            let reason = match db_error {
                Some(sqlx::Error::PoolTimedOut) => "pool_timed_out",
                Some(sqlx::Error::PoolClosed) => "pool_closed",
                Some(_) => "database",
                None => "internal",
            };
            let sqlstate = db_error
                .and_then(sqlx::Error::as_database_error)
                .and_then(|error| error.code());
            tracing::error!(
                target: "forest_server::secret_store_failure",
                reason,
                sqlstate = sqlstate.as_deref(),
                "secret store failure"
            );
            Status::internal("secret store failure")
        }
    }
}

fn to_proto(m: SecretMetadata, used_by: &HashMap<String, Vec<secrets::SecretUsage>>) -> OrgSecret {
    let rotation_due = m.rotation_due(Utc::now());
    let used_by = used_by
        .get(&m.name)
        .map(|uses| {
            uses.iter()
                .map(|u| SecretUsage {
                    kind: u.kind.to_string(),
                    name: u.name.clone(),
                    key: u.key.clone(),
                })
                .collect()
        })
        .unwrap_or_default();
    OrgSecret {
        organisation: m.organisation,
        name: m.name,
        version: m.version,
        created_at: m.created_at.to_rfc3339(),
        updated_at: m.updated_at.to_rfc3339(),
        updated_by: m.updated_by,
        description: m.description,
        rotate_after_days: m.rotate_after_days.unwrap_or(0),
        rotation_due,
        use_policy: m.policy,
        used_by,
        latest_version_disabled: m.latest_disabled,
    }
}

fn settings(
    description: Option<String>,
    rotate_after_days: Option<u32>,
    policy: Option<SecretUsePolicy>,
) -> SecretSettings {
    SecretSettings {
        description,
        rotate_after_days: rotate_after_days.map(|d| (d > 0).then_some(d)),
        policy: policy.map(|p| p.selectors),
        expected_policy: None,
    }
}

fn integration_of(integration_id: &str, purpose: &str) -> Option<String> {
    if !integration_id.is_empty() {
        return Some(integration_id.to_string());
    }
    let rest = purpose.strip_prefix("integration:")?;
    let id = rest.split('/').next().unwrap_or_default();
    (!id.is_empty()).then(|| id.to_string())
}

/// The username lookup and its fallbacks live in `forest-persistence`, so every store names an
/// actor the same way. This stays as the call the handlers already make.
pub(crate) async fn actor_label(db: &sqlx::PgPool, actor: &Actor) -> String {
    ActorLabels::new(PgActorLabels::new(db.clone()))
        .label(actor)
        .await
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

        let by = actor_label(&self.state.db, &actor).await;
        let secret = self
            .state
            .secret_store
            .set_with(
                &req.organisation,
                &req.name,
                &req.value,
                settings(req.description, req.rotate_after_days, req.use_policy),
                &by,
            )
            .await
            .map_err(to_status)?;

        Ok(Response::new(SetSecretResponse {
            secret: Some(with_usage(&self.state, secret).await?),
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

        let store = &self.state.secret_store;
        let secrets = store.list(&req.organisation).await.map_err(to_status)?;
        let used_by = store.used_by(&req.organisation).await.map_err(to_status)?;

        Ok(Response::new(ListSecretsResponse {
            secrets: secrets.into_iter().map(|s| to_proto(s, &used_by)).collect(),
        }))
    }

    async fn get_secret(
        &self,
        request: Request<GetSecretRequest>,
    ) -> Result<Response<GetSecretResponse>, Status> {
        let actor = authorize::extract_actor(&request)?;
        let req = request.into_inner();
        authorize::require_org_access(
            &self.state.db,
            &actor,
            &req.organisation,
            authorize::OrgRole::Member,
        )
        .await?;

        let secret = self
            .state
            .secret_store
            .get(&req.organisation, &req.name)
            .await
            .map_err(to_status)?
            .ok_or_else(|| to_status(SecretError::NotFound(req.name.clone())))?;

        Ok(Response::new(GetSecretResponse {
            secret: Some(with_usage(&self.state, secret).await?),
        }))
    }

    async fn update_secret(
        &self,
        request: Request<UpdateSecretRequest>,
    ) -> Result<Response<UpdateSecretResponse>, Status> {
        let actor = authorize::extract_actor(&request)?;
        let req = request.into_inner();
        authorize::require_org_access(
            &self.state.db,
            &actor,
            &req.organisation,
            authorize::OrgRole::Admin,
        )
        .await?;

        let by = actor_label(&self.state.db, &actor).await;
        let secret = self
            .state
            .secret_store
            .configure(
                &req.organisation,
                &req.name,
                SecretSettings {
                    expected_policy: req.expected_use_policy.map(|p| p.selectors),
                    ..settings(req.description, req.rotate_after_days, req.use_policy)
                },
                &by,
            )
            .await
            .map_err(to_status)?;

        Ok(Response::new(UpdateSecretResponse {
            secret: Some(with_usage(&self.state, secret).await?),
        }))
    }

    async fn list_secret_versions(
        &self,
        request: Request<ListSecretVersionsRequest>,
    ) -> Result<Response<ListSecretVersionsResponse>, Status> {
        let actor = authorize::extract_actor(&request)?;
        let req = request.into_inner();
        authorize::require_org_access(
            &self.state.db,
            &actor,
            &req.organisation,
            authorize::OrgRole::Member,
        )
        .await?;

        let versions = self
            .state
            .secret_store
            .versions(&req.organisation, &req.name)
            .await
            .map_err(to_status)?;

        Ok(Response::new(ListSecretVersionsResponse {
            versions: versions
                .into_iter()
                .map(|v| SecretVersion {
                    version: v.version,
                    set_at: v.set_at.to_rfc3339(),
                    set_by: v.set_by,
                    disabled: v.disabled_at.is_some(),
                    disabled_at: v.disabled_at.map(|t| t.to_rfc3339()).unwrap_or_default(),
                    disabled_by: v.disabled_by.unwrap_or_default(),
                })
                .collect(),
        }))
    }

    async fn disable_secret_version(
        &self,
        request: Request<DisableSecretVersionRequest>,
    ) -> Result<Response<DisableSecretVersionResponse>, Status> {
        let actor = authorize::extract_actor(&request)?;
        let req = request.into_inner();
        authorize::require_org_access(
            &self.state.db,
            &actor,
            &req.organisation,
            authorize::OrgRole::Admin,
        )
        .await?;

        let by = actor_label(&self.state.db, &actor).await;
        self.state
            .secret_store
            .disable_version(&req.organisation, &req.name, req.version, &by)
            .await
            .map_err(to_status)?;

        Ok(Response::new(DisableSecretVersionResponse {}))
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

        let by = actor_label(&self.state.db, &actor).await;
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

        let used_by = SecretUse {
            integration: integration_of(&req.integration_id, &req.purpose),
            ..SecretUse::default()
        };
        let resolved = self
            .state
            .secret_store
            .resolve(&req.organisation, &req.name, &req.purpose, &used_by)
            .await
            .map_err(to_status)?;

        Ok(Response::new(ResolveSecretResponse {
            value: resolved.value.to_string(),
            version: resolved.version,
        }))
    }
}

async fn with_usage(state: &State, secret: SecretMetadata) -> Result<OrgSecret, Status> {
    let used_by = state
        .secret_store
        .used_by(&secret.organisation)
        .await
        .map_err(to_status)?;
    Ok(to_proto(secret, &used_by))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_integration_comes_from_the_field_or_the_purpose_prefix() {
        assert_eq!(
            integration_of("abc", "integration:other/delivery:1"),
            Some("abc".into())
        );
        assert_eq!(
            integration_of("", "integration:abc/delivery:1"),
            Some("abc".into())
        );
        assert_eq!(integration_of("", "integration:/delivery:1"), None);
        assert_eq!(integration_of("", "release:1/destination:prod"), None);
    }

    #[test]
    fn a_zero_interval_clears_and_an_absent_one_is_left_alone() {
        assert_eq!(settings(None, Some(0), None).rotate_after_days, Some(None));
        assert_eq!(
            settings(None, Some(7), None).rotate_after_days,
            Some(Some(7))
        );
        assert_eq!(settings(None, None, None).rotate_after_days, None);
        assert!(settings(None, None, None).is_empty());
    }
}
