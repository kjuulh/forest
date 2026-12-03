use std::sync::Arc;

use forage_core::integrations::event_sink::secrets::{SecretError, SecretResolver, SecretValue};
use forage_core::platform::{
    ForestSecrets, OrgSecret, OrgSecretVersion, PlatformError, SecretSettingsUpdate, SecretUsage,
};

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
        description: s.description,
        rotate_after_days: (s.rotate_after_days > 0).then_some(s.rotate_after_days),
        rotation_due: s.rotation_due,
        use_policy: s.use_policy,
        used_by: s
            .used_by
            .into_iter()
            .map(|u| SecretUsage {
                kind: u.kind,
                name: u.name,
                key: u.key,
            })
            .collect(),
        latest_version_disabled: s.latest_version_disabled,
    }
}

fn integration_of(purpose: &str) -> String {
    purpose
        .strip_prefix("integration:")
        .and_then(|rest| rest.split('/').next())
        .unwrap_or_default()
        .to_string()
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
                ..Default::default()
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

    #[tracing::instrument(skip_all)]
    async fn get_secret(
        &self,
        access_token: &str,
        organisation: &str,
        name: &str,
    ) -> Result<OrgSecret, PlatformError> {
        let req = platform_authed_request(
            access_token,
            forage_grpc::GetSecretRequest {
                organisation: organisation.into(),
                name: name.into(),
            },
        )?;
        let resp = self
            .secret_client()
            .get_secret(req)
            .await
            .map_err(map_platform_status)?;
        resp.into_inner()
            .secret
            .map(org_secret)
            .ok_or_else(|| PlatformError::Other("forest returned no secret".into()))
    }

    #[tracing::instrument(skip_all)]
    async fn update_secret(
        &self,
        access_token: &str,
        organisation: &str,
        name: &str,
        settings: SecretSettingsUpdate,
    ) -> Result<OrgSecret, PlatformError> {
        let req = platform_authed_request(
            access_token,
            forage_grpc::UpdateSecretRequest {
                organisation: organisation.into(),
                name: name.into(),
                description: settings.description,
                rotate_after_days: settings.rotate_after_days,
                use_policy: settings
                    .use_policy
                    .map(|selectors| forage_grpc::SecretUsePolicy { selectors }),
                expected_use_policy: settings
                    .expected_use_policy
                    .map(|selectors| forage_grpc::SecretUsePolicy { selectors }),
            },
        )?;
        let resp = self
            .secret_client()
            .update_secret(req)
            .await
            .map_err(|status| match status.code() {
                tonic::Code::Aborted => PlatformError::InvalidArgument(
                    "The use policy changed since this page was opened. Review the current policy and save again."
                        .into(),
                ),
                _ => map_platform_status(status),
            })?;
        resp.into_inner()
            .secret
            .map(org_secret)
            .ok_or_else(|| PlatformError::Other("forest returned no secret".into()))
    }

    #[tracing::instrument(skip_all)]
    async fn list_secret_versions(
        &self,
        access_token: &str,
        organisation: &str,
        name: &str,
    ) -> Result<Vec<OrgSecretVersion>, PlatformError> {
        let req = platform_authed_request(
            access_token,
            forage_grpc::ListSecretVersionsRequest {
                organisation: organisation.into(),
                name: name.into(),
            },
        )?;
        let resp = self
            .secret_client()
            .list_secret_versions(req)
            .await
            .map_err(map_platform_status)?;
        Ok(resp
            .into_inner()
            .versions
            .into_iter()
            .map(|v| OrgSecretVersion {
                version: v.version,
                set_at: v.set_at,
                set_by: v.set_by,
                disabled: v.disabled,
                disabled_at: v.disabled_at,
                disabled_by: v.disabled_by,
            })
            .collect())
    }

    #[tracing::instrument(skip_all)]
    async fn disable_secret_version(
        &self,
        access_token: &str,
        organisation: &str,
        name: &str,
        version: i64,
    ) -> Result<(), PlatformError> {
        let req = platform_authed_request(
            access_token,
            forage_grpc::DisableSecretVersionRequest {
                organisation: organisation.into(),
                name: name.into(),
                version,
            },
        )?;
        self.secret_client()
            .disable_secret_version(req)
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
                integration_id: integration_of(purpose),
            },
        )
        .map_err(unavailable)?;
        match self.grpc.secret_client().resolve_secret(req).await {
            Ok(resp) => Ok(SecretValue::new(resp.into_inner().value)),
            Err(status) => Err(classify_resolve_error(name, status.code())),
        }
    }
}
