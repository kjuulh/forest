use forest_grpc_interface::{event_sink_service_server::EventSinkService, *};
use tonic::{Request, Response, Status};

use crate::{
    event_sinks::{Changes, Definition, EventSinkRecord, Filters, Matching, SinkError},
    grpc::{authorize, secrets::actor_label},
    state::State,
};

pub struct EventSinksServer {
    pub state: State,
}

fn to_status(e: SinkError) -> Status {
    match e {
        SinkError::Invalid(m) => Status::invalid_argument(m),
        SinkError::NotFound(_) => Status::not_found(e.to_string()),
        SinkError::AlreadyExists(m) => Status::already_exists(m),
        SinkError::Conflict => Status::aborted(e.to_string()),
        SinkError::Internal(e) => {
            tracing::error!("event sink store: {e:#}");
            Status::internal("event sink store failure")
        }
    }
}

fn filters_from(f: Option<EventSinkFilters>) -> Filters {
    let f = f.unwrap_or_default();
    Filters {
        projects: f.projects,
        environments: f.environments,
        event_types: f.event_types,
    }
}

fn definition_from(d: Option<EventSinkDefinition>) -> Result<Definition, Status> {
    let d = d.ok_or_else(|| Status::invalid_argument("definition is required"))?;
    Ok(Definition {
        sink: d.sink,
        credential: Some(d.credential),
        filters: filters_from(d.filters),
        mapping: d.mapping,
        enabled: d.enabled,
    })
}

fn to_proto(r: EventSinkRecord) -> forest_grpc_interface::EventSink {
    forest_grpc_interface::EventSink {
        id: r.id.to_string(),
        organisation: r.organisation,
        name: r.name,
        sink: r.definition.sink,
        credential: r.definition.credential.unwrap_or_default(),
        filters: Some(EventSinkFilters {
            projects: r.definition.filters.projects,
            environments: r.definition.filters.environments,
            event_types: r.definition.filters.event_types,
        }),
        mapping: r.definition.mapping,
        enabled: r.definition.enabled,
        revision: r.revision,
        created_at: r.created_at.to_rfc3339(),
        created_by: r.created_by,
        updated_at: r.updated_at.to_rfc3339(),
        updated_by: r.updated_by,
    }
}

fn parse_id(id: &str) -> Result<uuid::Uuid, Status> {
    uuid::Uuid::parse_str(id).map_err(|_| Status::invalid_argument("an event sink id is a UUID"))
}

#[async_trait::async_trait]
impl EventSinkService for EventSinksServer {
    async fn create_event_sink(
        &self,
        request: Request<CreateEventSinkRequest>,
    ) -> Result<Response<CreateEventSinkResponse>, Status> {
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
        let sink = self
            .state
            .event_sinks()
            .create(
                &req.organisation,
                &req.name,
                definition_from(req.definition)?,
                &by,
            )
            .await
            .map_err(to_status)?;
        tracing::info!(organisation = %req.organisation, name = %req.name, by = %by, "event sink created");

        Ok(Response::new(CreateEventSinkResponse {
            event_sink: Some(to_proto(sink)),
        }))
    }

    async fn update_event_sink(
        &self,
        request: Request<UpdateEventSinkRequest>,
    ) -> Result<Response<UpdateEventSinkResponse>, Status> {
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
        let changes = Changes {
            sink: req.sink,
            credential: req.credential.map(Some),
            filters: req.filters.map(|f| filters_from(Some(f))),
            mapping: req.mapping,
            enabled: req.enabled,
        };
        let sink = self
            .state
            .event_sinks()
            .update(
                &req.organisation,
                &req.name,
                changes,
                req.expected_revision,
                &by,
            )
            .await
            .map_err(to_status)?;

        Ok(Response::new(UpdateEventSinkResponse {
            event_sink: Some(to_proto(sink)),
        }))
    }

    async fn delete_event_sink(
        &self,
        request: Request<DeleteEventSinkRequest>,
    ) -> Result<Response<DeleteEventSinkResponse>, Status> {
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
            .event_sinks()
            .delete(&req.organisation, &req.name, &by)
            .await
            .map_err(to_status)?;
        tracing::info!(organisation = %req.organisation, name = %req.name, by = %by, "event sink deleted");

        Ok(Response::new(DeleteEventSinkResponse {}))
    }

    async fn get_event_sink(
        &self,
        request: Request<GetEventSinkRequest>,
    ) -> Result<Response<GetEventSinkResponse>, Status> {
        let actor = authorize::extract_actor(&request)?;
        let req = request.into_inner();
        authorize::require_org_access(
            &self.state.db,
            &actor,
            &req.organisation,
            authorize::OrgRole::Member,
        )
        .await?;

        let store = self.state.event_sinks();
        let sink = match req.lookup {
            Some(get_event_sink_request::Lookup::Name(name)) => {
                store.get(&req.organisation, &name).await
            }
            Some(get_event_sink_request::Lookup::Id(id)) => {
                store.get_by_id(&req.organisation, parse_id(&id)?).await
            }
            None => return Err(Status::invalid_argument("a name or an id is required")),
        }
        .map_err(to_status)?
        .ok_or_else(|| Status::not_found("event sink not found"))?;

        Ok(Response::new(GetEventSinkResponse {
            event_sink: Some(to_proto(sink)),
        }))
    }

    async fn list_event_sinks(
        &self,
        request: Request<ListEventSinksRequest>,
    ) -> Result<Response<ListEventSinksResponse>, Status> {
        let actor = authorize::extract_actor(&request)?;
        let req = request.into_inner();
        let organisation = if req.organisation.is_empty() {
            if !matches!(actor, crate::actor::Actor::ServiceAccount { .. }) {
                return Err(Status::permission_denied(
                    "listing every organisation's event sinks requires service account authentication",
                ));
            }
            None
        } else {
            authorize::require_org_access(
                &self.state.db,
                &actor,
                &req.organisation,
                authorize::OrgRole::Member,
            )
            .await?;
            Some(req.organisation.as_str())
        };

        let matching = req.matching.as_ref().map(|m| Matching {
            project: &m.project,
            environment: &m.environment,
            event_type: &m.event_type,
        });
        let sinks = self
            .state
            .event_sinks()
            .list(organisation, matching)
            .await
            .map_err(to_status)?;

        Ok(Response::new(ListEventSinksResponse {
            event_sinks: sinks.into_iter().map(to_proto).collect(),
        }))
    }

    async fn import_event_sink(
        &self,
        request: Request<ImportEventSinkRequest>,
    ) -> Result<Response<ImportEventSinkResponse>, Status> {
        let _actor = authorize::unauthenticated_actor(&request)
            .require_authenticated()?
            .require_service_account()?;
        let req = request.into_inner();

        let created_by = if req.created_by.trim().is_empty() {
            "service-account".to_string()
        } else {
            req.created_by.chars().take(256).collect()
        };
        let (sink, imported) = self
            .state
            .event_sinks()
            .import(
                &req.organisation,
                &req.name,
                parse_id(&req.id)?,
                definition_from(req.definition)?,
                &created_by,
            )
            .await
            .map_err(to_status)?;
        tracing::info!(organisation = %req.organisation, name = %req.name, id = %req.id, imported, "event sink import");

        Ok(Response::new(ImportEventSinkResponse {
            event_sink: sink.map(to_proto),
            imported,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_credential_in_a_definition_means_none_after_normalising() {
        let def = definition_from(Some(EventSinkDefinition {
            sink: "dash0".into(),
            credential: String::new(),
            filters: None,
            mapping: "#{}".into(),
            enabled: true,
        }))
        .unwrap();

        let def = crate::domains::event_sink::normalise(def).unwrap();

        assert_eq!(def.credential, None);
        assert_eq!(def.filters, Filters::default());
    }

    #[test]
    fn a_missing_definition_is_invalid() {
        assert_eq!(
            definition_from(None).unwrap_err().code(),
            tonic::Code::InvalidArgument
        );
    }

    #[test]
    fn domain_conflicts_map_to_aborted_and_duplicates_to_already_exists() {
        assert_eq!(to_status(SinkError::Conflict).code(), tonic::Code::Aborted);
        assert_eq!(
            to_status(SinkError::AlreadyExists("x".into())).code(),
            tonic::Code::AlreadyExists
        );
        assert_eq!(
            to_status(SinkError::NotFound("x".into())).code(),
            tonic::Code::NotFound
        );
    }
}
