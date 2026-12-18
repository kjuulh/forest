use forest_grpc_interface::{IntegrationEvent, OrgEvent};
use forest_persistence::repositories::{
    integration_events::StoredEvent, org_event_log::OrgEventRow,
};

pub fn org_event(row: OrgEventRow) -> OrgEvent {
    let metadata = match row.metadata.as_object() {
        Some(m) => m
            .iter()
            .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
            .collect(),
        None => Default::default(),
    };

    OrgEvent {
        sequence: row.sequence,
        event_id: row.event_id.to_string(),
        timestamp: row.created_at.to_rfc3339(),
        organisation: row.organisation,
        project: row.project,
        resource_type: row.resource_type,
        action: row.action,
        resource_id: row.resource_id,
        metadata,
    }
}

pub fn integration_event(row: StoredEvent) -> IntegrationEvent {
    IntegrationEvent {
        id: row.id.to_string(),
        r#type: row.event_type,
        schema: row.schema,
        organisation: row.organisation,
        project: row.project,
        occurred_at: row.occurred_at.to_rfc3339(),
        payload: row.payload.to_string(),
    }
}
