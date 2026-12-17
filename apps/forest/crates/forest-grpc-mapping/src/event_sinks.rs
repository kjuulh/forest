use forest_domain::event_sinks::{Changes, Definition, Filters};
use forest_grpc_interface::{EventSink, EventSinkDefinition, EventSinkFilters, EventSinkMatch};
use forest_persistence::repositories::event_sinks::{EventSinkRecord, EventSinksError, Matching};
use tonic::Status;
use uuid::Uuid;

pub fn filters_from(f: Option<EventSinkFilters>) -> Filters {
    let f = f.unwrap_or_default();
    Filters {
        projects: f.projects,
        environments: f.environments,
        event_types: f.event_types,
    }
}

pub fn definition_from(d: Option<EventSinkDefinition>) -> Result<Definition, Status> {
    let d = d.ok_or_else(|| Status::invalid_argument("definition is required"))?;
    Ok(Definition {
        sink: d.sink,
        credential: Some(d.credential),
        filters: filters_from(d.filters),
        mapping: d.mapping,
        enabled: d.enabled,
    })
}

/// The partial update: an absent field leaves the stored one, and an empty credential clears it.
pub fn changes(
    sink: Option<String>,
    credential: Option<String>,
    filters: Option<EventSinkFilters>,
    mapping: Option<String>,
    enabled: Option<bool>,
) -> Changes {
    Changes {
        sink,
        credential: credential.map(Some),
        filters: filters.map(|f| filters_from(Some(f))),
        mapping,
        enabled,
    }
}

/// The optional event match: when set, only enabled sinks whose filters match are listed.
pub fn matching(m: Option<&EventSinkMatch>) -> Option<Matching<'_>> {
    m.map(|m| Matching {
        project: &m.project,
        environment: &m.environment,
        event_type: &m.event_type,
    })
}

pub fn to_proto(r: EventSinkRecord) -> EventSink {
    EventSink {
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

pub fn parse_id(id: &str) -> Result<Uuid, Status> {
    Uuid::parse_str(id).map_err(|_| Status::invalid_argument("an event sink id is a UUID"))
}

pub fn to_status(e: EventSinksError) -> Status {
    match e {
        EventSinksError::Invalid(m) => Status::invalid_argument(m),
        EventSinksError::NotFound(_) => Status::not_found(e.to_string()),
        EventSinksError::AlreadyExists(m) => Status::already_exists(m),
        EventSinksError::Conflict => Status::aborted(e.to_string()),
        EventSinksError::Internal(e) => {
            tracing::error!("event sink store: {e:#}");
            Status::internal("event sink store failure")
        }
    }
}

#[cfg(test)]
mod tests {
    use chrono::{DateTime, Utc};
    use forest_domain::event_sinks::normalise;
    use tonic::Code;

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

        let def = normalise(def).unwrap();

        assert_eq!(def.credential, None);
        assert_eq!(def.filters, Filters::default());
    }

    #[test]
    fn a_missing_definition_is_invalid() {
        assert_eq!(
            definition_from(None).unwrap_err().code(),
            Code::InvalidArgument
        );
    }

    /// Every error variant, on the wire. The codes and the wording are what clients and the
    /// acceptance tests rely on, so a change has to be deliberate.
    #[test]
    fn every_error_variant_keeps_its_status() {
        let cases = [
            (
                EventSinksError::Invalid("the mapping does not compile".into()),
                Code::InvalidArgument,
                "the mapping does not compile",
            ),
            (
                EventSinksError::NotFound("event sink 'dash0'".into()),
                Code::NotFound,
                "event sink 'dash0' not found",
            ),
            (
                EventSinksError::AlreadyExists("event sink 'dash0' already exists".into()),
                Code::AlreadyExists,
                "event sink 'dash0' already exists",
            ),
            (
                EventSinksError::Conflict,
                Code::Aborted,
                "the event sink changed while this request ran; read it again and retry",
            ),
            (
                EventSinksError::Internal(anyhow::anyhow!("boom")),
                Code::Internal,
                "event sink store failure",
            ),
        ];
        for (error, code, message) in cases {
            let status = to_status(error);
            assert_eq!(status.code(), code);
            assert_eq!(status.message(), message);
        }
    }

    /// A stored record, on the wire: the field mapping and the timestamp format both matter,
    /// because a client parses them.
    #[test]
    fn a_record_keeps_its_wire_message() {
        let at: DateTime<Utc> = "2026-12-03T12:00:00Z".parse().unwrap();
        let record = EventSinkRecord {
            id: Uuid::from_u128(7),
            organisation: "acme".into(),
            name: "dash0".into(),
            definition: Definition {
                sink: "dash0".into(),
                credential: Some("dash0-ingest".into()),
                filters: Filters {
                    projects: vec!["api".into()],
                    environments: vec!["prod".into()],
                    event_types: vec!["deployment.*".into()],
                },
                mapping: "#{}".into(),
                enabled: true,
            },
            revision: 3,
            created_at: at,
            created_by: "alice".into(),
            updated_at: at,
            updated_by: "bob".into(),
        };

        let proto = to_proto(record);

        assert_eq!(proto.id, Uuid::from_u128(7).to_string());
        assert_eq!(proto.organisation, "acme");
        assert_eq!(proto.name, "dash0");
        assert_eq!(proto.sink, "dash0");
        assert_eq!(proto.credential, "dash0-ingest");
        assert_eq!(
            proto.filters,
            Some(EventSinkFilters {
                projects: vec!["api".into()],
                environments: vec!["prod".into()],
                event_types: vec!["deployment.*".into()],
            })
        );
        assert_eq!(proto.mapping, "#{}");
        assert!(proto.enabled);
        assert_eq!(proto.revision, 3);
        assert_eq!(proto.created_at, "2026-12-03T12:00:00+00:00");
        assert_eq!(proto.created_by, "alice");
        assert_eq!(proto.updated_at, "2026-12-03T12:00:00+00:00");
        assert_eq!(proto.updated_by, "bob");
    }
}
