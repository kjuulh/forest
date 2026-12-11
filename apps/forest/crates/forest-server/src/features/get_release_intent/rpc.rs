use connectrpc::{
    ConnectError, Encodable, ErrorDetail, RequestContext, Response, ServiceRequest, ServiceResult,
};
use forest_release_intents_proto::forest::v1 as wire;
use uuid::Uuid;
use wire::{get_release_intent_request as get, list_release_intents_request as list};

use crate::{
    actor::Actor,
    grpc::authorize::{OrgRole, require_org_access},
    persistence::repositories::release_intents::Intent,
    queries::get_release_intent::{
        DetailPage, IntentIdentifier, ReadError, ReleaseIntentQuery, Scope,
    },
};

pub(crate) struct ReleaseIntentRpc(pub(crate) ReleaseIntentQuery);

impl wire::ReleaseIntentService for ReleaseIntentRpc {
    async fn get_release_intent<'a>(
        &'a self,
        ctx: RequestContext,
        request: ServiceRequest<'_, wire::GetReleaseIntentRequest>,
    ) -> ServiceResult<impl Encodable<wire::GetReleaseIntentResponse> + Send + use<'a>> {
        let actor = actor(&ctx)?;
        let req = request.to_owned_message();
        let organisation = name(&req.organisation, "organisation")?;
        let project = req
            .project
            .as_deref()
            .map(|p| name(p, "project"))
            .transpose()?;
        let identifier = match req.identifier {
            Some(get::Identifier::Id(id)) => IntentIdentifier::Exact(uuid(&id)?),
            Some(get::Identifier::IdPrefix(prefix)) => IntentIdentifier::prefix(&prefix)
                .ok_or_else(|| {
                    ConnectError::invalid_argument(
                        "expected an intent prefix of 8 to 31 hex digits",
                    )
                })?,
            None => {
                return Err(ConnectError::invalid_argument(
                    "an intent UUID or prefix is required",
                ));
            }
        };
        if req.continuation.is_some() && !matches!(identifier, IntentIdentifier::Exact(_)) {
            return Err(ConnectError::invalid_argument(
                "use a full intent UUID to continue detail paging",
            ));
        }
        let page = match req.continuation.as_ref() {
            Some(get::Continuation::StagePageToken(token)) => DetailPage::Stage(token),
            Some(get::Continuation::StepPageToken(token)) => DetailPage::Step(token),
            None => DetailPage::First,
        };
        let scope = self.scope(actor, organisation, project).await?;
        let result = self
            .0
            .get(&scope, identifier, page, req.strong)
            .await
            .map_err(read_error)?;
        let response = wire::GetReleaseIntentResponse {
            intent: Some(summary(result.intent, organisation)).into(),
            annotation: result.annotation.map(convert).transpose()?.into(),
            stages: result
                .stages
                .into_iter()
                .map(convert)
                .collect::<Result<_, _>>()?,
            steps: result
                .steps
                .into_iter()
                .map(convert)
                .collect::<Result<_, _>>()?,
            next_stage_page_token: result.next_stage,
            next_step_page_token: result.next_step,
            ..Default::default()
        };
        bounded(response)
    }

    async fn list_release_intents<'a>(
        &'a self,
        ctx: RequestContext,
        request: ServiceRequest<'_, wire::ListReleaseIntentsRequest>,
    ) -> ServiceResult<impl Encodable<wire::ListReleaseIntentsResponse> + Send + use<'a>> {
        let actor = actor(&ctx)?;
        let req = request.to_owned_message();
        let page_size = match req.page_size {
            0 => 50,
            size @ 1..=100 => size as usize,
            _ => {
                return Err(ConnectError::invalid_argument(
                    "page_size must be between 0 and 100",
                ));
            }
        };
        let org = req
            .organisation
            .as_deref()
            .map(|s| name(s, "organisation"))
            .transpose()?;
        let project = req
            .project
            .as_deref()
            .map(|p| name(p, "project"))
            .transpose()?;
        let (scope, artifact) = match req.filter {
            Some(list::Filter::Slug(slug)) => {
                let found = self
                    .0
                    .repo
                    .slug_scope(name(&slug, "slug")?)
                    .await
                    .map_err(sql_error)?
                    .ok_or_else(|| read_error(ReadError::NotFound))?;
                if org.is_some_and(|o| o != found.organisation)
                    || project.is_some_and(|p| p != found.project)
                {
                    return Err(read_error(ReadError::NotFound));
                }
                (
                    self.scope(actor, &found.organisation, Some(&found.project))
                        .await?,
                    Some(found.artifact_id),
                )
            }
            filter => {
                let org =
                    org.ok_or_else(|| ConnectError::invalid_argument("organisation is required"))?;
                let artifact = if let Some(list::Filter::ArtifactId(id)) = filter {
                    if project.is_none() {
                        return Err(ConnectError::invalid_argument(
                            "project is required with an artifact UUID",
                        ));
                    }
                    Some(uuid(&id)?)
                } else {
                    None
                };
                (self.scope(actor, org, project).await?, artifact)
            }
        };
        let (intents, next_page_token) = self
            .0
            .list(&scope, artifact, page_size, &req.page_token, req.strong)
            .await
            .map_err(read_error)?;
        bounded(wire::ListReleaseIntentsResponse {
            intents: intents
                .into_iter()
                .map(|intent| summary(intent, &scope.organisation))
                .collect(),
            next_page_token,
            ..Default::default()
        })
    }

    async fn watch_release_intent<'a>(
        &'a self,
        ctx: RequestContext,
        request: ServiceRequest<'_, wire::WatchReleaseIntentRequest>,
    ) -> ServiceResult<impl Encodable<wire::WatchReleaseIntentResponse> + Send + use<'a>> {
        let actor = actor(&ctx)?;
        let req = request.to_owned_message();
        let organisation = name(&req.organisation, "organisation")?;
        let project = req
            .project
            .as_deref()
            .map(|p| name(p, "project"))
            .transpose()?;
        let id = uuid(&req.id)?;
        let scope = self.scope(actor, organisation, project).await?;
        let generation = self
            .0
            .watch(&scope, id, req.projection_receipt.as_deref())
            .await
            .map_err(read_error)?;
        let current = self.scope(actor, organisation, project).await?;
        if current.org_id != scope.org_id || current.project != scope.project {
            return Err(read_error(ReadError::NotFound));
        }
        bounded(wire::WatchReleaseIntentResponse {
            generation: generation as u64,
            ..Default::default()
        })
    }
}

impl ReleaseIntentRpc {
    async fn scope(
        &self,
        actor: &Actor,
        organisation: &str,
        project: Option<&str>,
    ) -> Result<Scope, ConnectError> {
        let access = require_org_access(&self.0.repo.0, actor, organisation, OrgRole::Member)
            .await
            .map_err(|err| match err.code() {
                tonic::Code::NotFound | tonic::Code::PermissionDenied => {
                    read_error(ReadError::NotFound)
                }
                _ => ConnectError::internal("could not authorize release read"),
            })?;
        let project = match project {
            Some(name) => Some(
                self.0
                    .repo
                    .project_id(access.organisation_id, name)
                    .await
                    .map_err(sql_error)?
                    .ok_or_else(|| read_error(ReadError::NotFound))?,
            ),
            None => None,
        };
        Ok(Scope {
            org_id: access.organisation_id,
            organisation: organisation.into(),
            project,
        })
    }
}

fn actor(ctx: &RequestContext) -> Result<&Actor, ConnectError> {
    ctx.extensions()
        .get::<Actor>()
        .ok_or_else(|| ConnectError::unauthenticated("authentication required"))
}

fn name<'a>(name: &'a str, field: &str) -> Result<&'a str, ConnectError> {
    if name.is_empty() || name.len() > 1024 || name.contains('\0') {
        return Err(ConnectError::invalid_argument(format!("invalid {field}")));
    }
    Ok(name)
}

fn uuid(id: &str) -> Result<Uuid, ConnectError> {
    id.parse()
        .map_err(|_| ConnectError::invalid_argument("invalid UUID"))
}

fn summary(row: Intent, org: &str) -> wire::ReleaseIntentReadSummary {
    wire::ReleaseIntentReadSummary {
        id: row.id.to_string(),
        artifact_id: row.artifact_id.to_string(),
        annotation_id: row.annotation_id.to_string(),
        project: Some(wire::Project {
            organisation: org.into(),
            project: row.project,
            ..Default::default()
        })
        .into(),
        slug: row.slug,
        created_at: Some(buffa_types::google::protobuf::Timestamp {
            seconds: row.created.timestamp(),
            nanos: row.created.timestamp_subsec_nanos() as i32,
            ..Default::default()
        })
        .into(),
        status: row.status,
        ..Default::default()
    }
}

fn convert<A: prost::Message, B: buffa::Message>(value: A) -> Result<B, ConnectError> {
    B::decode_from_slice(&value.encode_to_vec()).map_err(|err| {
        tracing::error!(%err, "shared release message conversion failed");
        ConnectError::internal("could not encode release detail")
    })
}

fn bounded<T: buffa::Message>(response: T) -> ServiceResult<T> {
    if response.encoded_len() > 1024 * 1024 {
        return Err(read_error(ReadError::TooLarge));
    }
    Response::ok(response)
}

fn sql_error(err: sqlx::Error) -> ConnectError {
    read_error(ReadError::Sql(err))
}

fn read_error(err: ReadError) -> ConnectError {
    let (error, reason) = match &err {
        ReadError::NotFound => (
            ConnectError::not_found(err.to_string()),
            "release_intent_not_found",
        ),
        ReadError::Ambiguous => (
            ConnectError::failed_precondition(err.to_string()),
            "ambiguous_intent_prefix",
        ),
        ReadError::BadToken => (
            ConnectError::invalid_argument(err.to_string()),
            "invalid_page_token",
        ),
        ReadError::BadReceipt => (
            ConnectError::invalid_argument(err.to_string()),
            "invalid_projection_receipt",
        ),
        ReadError::ProjectionUnavailable => (
            ConnectError::unavailable(err.to_string()),
            "release_projection_unavailable",
        ),
        ReadError::ProjectionTimeout => (
            ConnectError::deadline_exceeded(err.to_string()),
            "release_projection_timeout",
        ),
        ReadError::ProjectionBusy => (
            ConnectError::resource_exhausted(err.to_string()),
            "release_projection_busy",
        ),
        ReadError::TooLarge => (
            ConnectError::resource_exhausted(err.to_string()),
            "release_detail_too_large",
        ),
        ReadError::Sql(e)
            if matches!(e, sqlx::Error::PoolTimedOut)
                || e.as_database_error().and_then(|db| db.code()).as_deref() == Some("57014") =>
        {
            (
                ConnectError::unavailable("release reads temporarily unavailable"),
                "release_read_unavailable",
            )
        }
        _ => {
            tracing::error!(%err, "release intent read failed");
            (
                ConnectError::internal("release intent read failed"),
                "release_read_failed",
            )
        }
    };
    error.with_detail(ErrorDetail::from_message(
        "forest.v1.ReleaseIntentError",
        &wire::ReleaseIntentError {
            reason: reason.into(),
            ..Default::default()
        },
    ))
}
