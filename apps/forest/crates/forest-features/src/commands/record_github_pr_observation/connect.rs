use std::num::NonZeroU64;

use connectrpc::{ConnectError, RequestContext, Response, ServiceRequest, ServiceResult};
use forest_infrastructure::runtime::platform_only::PlatformOnly;
use forest_release_intents_proto::forest::v1::{
    self as wire, __buffa::view::oneof::record_github_pr_observation_request::Hint as Input,
};
use uuid::Uuid;

use super::{Error, Hint, RecordError, RecordGithubPrObservation};

pub const AUTH: PlatformOnly = PlatformOnly::new(
    &[wire::GITHUB_PR_OBSERVATION_SERVICE_RECORD_GITHUB_PR_OBSERVATION_SPEC.procedure],
    "recording GitHub observations requires the platform service account",
);

impl RecordGithubPrObservation {
    pub async fn connect(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, wire::RecordGithubPrObservationRequest>,
    ) -> ServiceResult<wire::RecordGithubPrObservationResponse> {
        let actor = self.auth.actor(&ctx)?;
        self.auth.require_platform(&ctx, actor)?;
        let delivery_id = Uuid::try_parse(request.delivery_id)
            .ok()
            .filter(|id| !id.is_nil())
            .ok_or_else(|| ConnectError::invalid_argument("delivery_id must be a non-nil UUID"))?;
        let installation_id = positive(request.installation_id, "installation_id")?;
        let repository_id = positive(request.repository_id, "repository_id")?;
        let hint = match &request.hint {
            Some(Input::PrNumber(number)) => Hint::PullRequest {
                number: positive(*number, "pr_number")?,
            },
            Some(Input::BranchMoved(true)) => Hint::BranchMoved,
            Some(Input::ValidationCheckRunId(id)) => Hint::ValidationFinished {
                check_run_id: positive(*id, "validation_check_run_id")?,
            },
            Some(Input::RerequestedCheckRunId(id)) => Hint::CheckRerequested {
                check_run_id: positive(*id, "rerequested_check_run_id")?,
            },
            _ => {
                return Err(ConnectError::invalid_argument(
                    "a valid observation hint is required",
                ));
            }
        };
        let recorded = self
            .handle(installation_id, repository_id, delivery_id, hint)
            .await
            .map_err(to_connect)?;
        Response::ok(wire::RecordGithubPrObservationResponse {
            recorded,
            ..Default::default()
        })
    }
}

fn positive(value: u64, field: &str) -> Result<NonZeroU64, ConnectError> {
    NonZeroU64::new(value)
        .ok_or_else(|| ConnectError::invalid_argument(format!("{field} must be positive")))
}

fn to_connect(error: Error) -> ConnectError {
    match error {
        Error::OutsideScope | Error::UnknownOrganisation => {
            ConnectError::not_found("GitHub observation scope not found")
        }
        Error::Store(RecordError::InvalidIdentity) => {
            ConnectError::invalid_argument("invalid GitHub observation identity")
        }
        Error::Store(RecordError::Database(e)) => {
            let code = e.as_database_error().and_then(|db| db.code());
            if matches!(e, sqlx::Error::Io(_) | sqlx::Error::PoolTimedOut)
                || code.as_deref() == Some("57014")
            {
                ConnectError::unavailable("GitHub observation storage temporarily unavailable")
            } else {
                tracing::error!(
                    database_code = code.as_deref(),
                    "GitHub observation write failed"
                );
                ConnectError::internal("GitHub observation write failed")
            }
        }
    }
}
