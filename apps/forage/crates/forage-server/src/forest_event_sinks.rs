use forage_core::integrations::event_sink::definitions::{
    EventSink, EventSinkInput, ForestEventSinks,
};
use forage_core::integrations::event_sink::{EventFilters, IntegrationEventRecord};
use forage_core::platform::PlatformError;

use crate::forest_client::{
    FOREST_CALL_DEADLINE, GrpcForestClient, map_platform_status, platform_authed_request,
};

fn request<T>(token: &str, msg: T) -> Result<tonic::Request<T>, PlatformError> {
    let mut req = platform_authed_request(token, msg)?;
    req.set_timeout(FOREST_CALL_DEADLINE);
    Ok(req)
}

fn from_proto(s: forage_grpc::EventSink) -> EventSink {
    let filters = s.filters.unwrap_or_default();
    EventSink {
        id: s.id,
        organisation: s.organisation,
        name: s.name,
        sink: s.sink,
        credential: Some(s.credential).filter(|c| !c.is_empty()),
        filters: EventFilters {
            projects: filters.projects,
            environments: filters.environments,
            event_types: filters.event_types,
        },
        mapping: s.mapping,
        enabled: s.enabled,
        revision: s.revision,
        created_by: s.created_by,
        created_at: s.created_at,
        updated_at: s.updated_at,
        updated_by: s.updated_by,
    }
}

fn filters_proto(f: EventFilters) -> forage_grpc::EventSinkFilters {
    forage_grpc::EventSinkFilters {
        projects: f.projects,
        environments: f.environments,
        event_types: f.event_types,
    }
}

fn definition_proto(input: EventSinkInput) -> forage_grpc::EventSinkDefinition {
    forage_grpc::EventSinkDefinition {
        sink: input.sink,
        credential: input.credential.unwrap_or_default(),
        filters: Some(filters_proto(input.filters)),
        mapping: input.mapping,
        enabled: input.enabled,
    }
}

fn returned(sink: Option<forage_grpc::EventSink>) -> Result<EventSink, PlatformError> {
    sink.map(from_proto)
        .ok_or_else(|| PlatformError::Other("forest returned no event sink".into()))
}

#[async_trait::async_trait]
impl ForestEventSinks for GrpcForestClient {
    #[tracing::instrument(skip_all)]
    async fn list_event_sinks(
        &self,
        token: &str,
        organisation: &str,
    ) -> Result<Vec<EventSink>, PlatformError> {
        let req = request(
            token,
            forage_grpc::ListEventSinksRequest {
                organisation: organisation.into(),
                matching: None,
            },
        )?;
        let resp = self
            .event_sink_client()
            .list_event_sinks(req)
            .await
            .map_err(map_platform_status)?;
        Ok(resp
            .into_inner()
            .event_sinks
            .into_iter()
            .map(from_proto)
            .collect())
    }

    #[tracing::instrument(skip_all)]
    async fn list_all_event_sinks(&self, token: &str) -> Result<Vec<EventSink>, PlatformError> {
        self.list_event_sinks(token, "").await
    }

    #[tracing::instrument(skip_all)]
    async fn matching_event_sinks(
        &self,
        token: &str,
        event: &IntegrationEventRecord,
    ) -> Result<Vec<EventSink>, PlatformError> {
        let field = |k: &str| {
            event
                .payload
                .get(k)
                .and_then(serde_json::Value::as_str)
                .unwrap_or("")
                .to_string()
        };
        let req = request(
            token,
            forage_grpc::ListEventSinksRequest {
                organisation: event.organisation.clone(),
                matching: Some(forage_grpc::EventSinkMatch {
                    project: field("project"),
                    environment: field("environment"),
                    event_type: event.event_type.clone(),
                }),
            },
        )?;
        let resp = self
            .event_sink_client()
            .list_event_sinks(req)
            .await
            .map_err(map_platform_status)?;
        Ok(resp
            .into_inner()
            .event_sinks
            .into_iter()
            .map(from_proto)
            .collect())
    }

    #[tracing::instrument(skip_all)]
    async fn get_event_sink(
        &self,
        token: &str,
        organisation: &str,
        id: &str,
    ) -> Result<Option<EventSink>, PlatformError> {
        let req = request(
            token,
            forage_grpc::GetEventSinkRequest {
                organisation: organisation.into(),
                lookup: Some(forage_grpc::get_event_sink_request::Lookup::Id(id.into())),
            },
        )?;
        match self.event_sink_client().get_event_sink(req).await {
            Ok(resp) => Ok(resp.into_inner().event_sink.map(from_proto)),
            Err(status)
                if matches!(
                    status.code(),
                    tonic::Code::NotFound | tonic::Code::InvalidArgument
                ) =>
            {
                Ok(None)
            }
            Err(status) => Err(map_platform_status(status)),
        }
    }

    #[tracing::instrument(skip_all)]
    async fn create_event_sink(
        &self,
        token: &str,
        organisation: &str,
        name: &str,
        input: EventSinkInput,
    ) -> Result<EventSink, PlatformError> {
        let req = request(
            token,
            forage_grpc::CreateEventSinkRequest {
                organisation: organisation.into(),
                name: name.into(),
                definition: Some(definition_proto(input)),
            },
        )?;
        let resp = self
            .event_sink_client()
            .create_event_sink(req)
            .await
            .map_err(map_platform_status)?;
        returned(resp.into_inner().event_sink)
    }

    #[tracing::instrument(skip_all)]
    async fn update_event_sink(
        &self,
        token: &str,
        organisation: &str,
        name: &str,
        input: EventSinkInput,
        expected_revision: Option<i64>,
    ) -> Result<EventSink, PlatformError> {
        let req = request(
            token,
            forage_grpc::UpdateEventSinkRequest {
                organisation: organisation.into(),
                name: name.into(),
                sink: Some(input.sink),
                credential: Some(input.credential.unwrap_or_default()),
                filters: Some(filters_proto(input.filters)),
                mapping: Some(input.mapping),
                enabled: Some(input.enabled),
                expected_revision,
            },
        )?;
        let resp = self
            .event_sink_client()
            .update_event_sink(req)
            .await
            .map_err(|status| match status.code() {
                tonic::Code::Aborted => PlatformError::InvalidArgument(
                    "The event sink changed since this page was opened. Reload it and save again."
                        .into(),
                ),
                _ => map_platform_status(status),
            })?;
        returned(resp.into_inner().event_sink)
    }

    #[tracing::instrument(skip_all)]
    async fn delete_event_sink(
        &self,
        token: &str,
        organisation: &str,
        name: &str,
    ) -> Result<(), PlatformError> {
        let req = request(
            token,
            forage_grpc::DeleteEventSinkRequest {
                organisation: organisation.into(),
                name: name.into(),
            },
        )?;
        self.event_sink_client()
            .delete_event_sink(req)
            .await
            .map_err(map_platform_status)?;
        Ok(())
    }

    #[tracing::instrument(skip_all)]
    async fn import_event_sink(
        &self,
        token: &str,
        sink: &EventSink,
    ) -> Result<bool, PlatformError> {
        let req = request(
            token,
            forage_grpc::ImportEventSinkRequest {
                organisation: sink.organisation.clone(),
                name: sink.name.clone(),
                id: sink.id.clone(),
                definition: Some(definition_proto(sink.input())),
                created_by: sink.created_by.clone(),
            },
        )?;
        let resp = self
            .event_sink_client()
            .import_event_sink(req)
            .await
            .map_err(|status| match status.code() {
                tonic::Code::Unimplemented => PlatformError::Unavailable(
                    "this Forest does not offer ImportEventSink yet".into(),
                ),
                _ => map_platform_status(status),
            })?;
        Ok(resp.into_inner().imported)
    }
}
