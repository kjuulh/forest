use std::sync::Arc;

use forage_core::integrations::event_sink::secrets::{SecretError, SecretResolver, SecretValue};
use forage_core::platform::{ForestSecrets, OrgSecret, PlatformError};

use crate::forest_client::{
    GrpcForestClient, map_platform_status, platform_authed_request, service_request,
};

fn org_secret(s: forage_grpc::OrgSecret) -> OrgSecret {
    OrgSecret {
        name: s.name,
        version: s.version,
        created_at: s.created_at,
        updated_at: s.updated_at,
        updated_by: s.updated_by,
    }
}

#[async_trait::async_trait]
impl ForestSecrets for GrpcForestClient {
    #[tracing::instrument(skip_all)]
    async fn list_secrets(
        &self,
        access_token: &str,
        organisation: &str,
    ) -> Result<Vec<OrgSecret>, PlatformError> {
        let req = platform_authed_request(
            access_token,
            forage_grpc::ListSecretsRequest {
                organisation: organisation.into(),
            },
        )?;
        let resp = self
            .secret_client()
            .list_secrets(req)
            .await
            .map_err(map_platform_status)?;
        Ok(resp
            .into_inner()
            .secrets
            .into_iter()
            .map(org_secret)
            .collect())
    }

    #[tracing::instrument(skip_all)]
    async fn set_secret(
        &self,
        access_token: &str,
        organisation: &str,
        name: &str,
        value: &str,
    ) -> Result<OrgSecret, PlatformError> {
        let req = platform_authed_request(
            access_token,
            forage_grpc::SetSecretRequest {
                organisation: organisation.into(),
                name: name.into(),
                value: value.into(),
            },
        )?;
        let resp = self
            .secret_client()
            .set_secret(req)
            .await
            .map_err(map_platform_status)?;
        resp.into_inner()
            .secret
            .map(org_secret)
            .ok_or_else(|| PlatformError::Other("forest returned no secret".into()))
    }

    #[tracing::instrument(skip_all)]
    async fn delete_secret(
        &self,
        access_token: &str,
        organisation: &str,
        name: &str,
    ) -> Result<(), PlatformError> {
        let req = platform_authed_request(
            access_token,
            forage_grpc::DeleteSecretRequest {
                organisation: organisation.into(),
                name: name.into(),
            },
        )?;
        self.secret_client()
            .delete_secret(req)
            .await
            .map_err(map_platform_status)?;
        Ok(())
    }
}

/// Codes a retry cannot fix fail the delivery; the rest are retried.
pub(crate) fn classify_resolve_error(name: &str, code: tonic::Code) -> SecretError {
    use tonic::Code;
    match code {
        Code::NotFound => SecretError::NotFound(name.to_string()),
        Code::PermissionDenied
        | Code::Unauthenticated
        | Code::FailedPrecondition
        | Code::InvalidArgument => SecretError::Rejected(name.to_string(), format!("{code:?}")),
        _ => SecretError::Unavailable(name.to_string(), format!("{code:?}")),
    }
}

/// Resolves integration credentials as Forest's service account. Values are
/// not cached: Forest audits every resolve, so each send is one audit event.
pub struct ForestSecretResolver {
    pub grpc: Arc<GrpcForestClient>,
    pub service_token: String,
}

#[async_trait::async_trait]
impl SecretResolver for ForestSecretResolver {
    #[tracing::instrument(skip_all, fields(organisation = %organisation, secret = %name))]
    async fn resolve(
        &self,
        organisation: &str,
        name: &str,
        purpose: &str,
    ) -> Result<SecretValue, SecretError> {
        let unavailable = |why: String| SecretError::Unavailable(name.to_string(), why);
        let req = service_request(
            &self.service_token,
            forage_grpc::ResolveSecretRequest {
                organisation: organisation.into(),
                name: name.into(),
                purpose: purpose.into(),
            },
        )
        .map_err(unavailable)?;
        match self.grpc.secret_client().resolve_secret(req).await {
            Ok(resp) => Ok(SecretValue::new(resp.into_inner().value)),
            Err(status) => Err(classify_resolve_error(name, status.code())),
        }
    }
}
