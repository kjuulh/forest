use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use serde_json::{Map, Value, json};

const SCOPE_NAME: &str = "forest.integrations";
pub const ORGANISATION_ATTRIBUTE: &str = "forest.organisation";

/// Every resource is stamped with `forest.organisation` = `organisation`,
/// overwriting whatever the mapping set, so one organisation cannot emit
/// records attributed to another in a sink they share.
pub fn to_logs_request(
    payload: &Value,
    organisation: &str,
    observed: DateTime<Utc>,
    test: bool,
) -> Result<Value, String> {
    let records: Vec<&Value> = match payload {
        Value::Array(items) => items.iter().collect(),
        Value::Object(_) => vec![payload],
        _ => {
            return Err("an OTLP logs mapping must return a record map or an array of them".into());
        }
    };
    if records.is_empty() {
        return Err("the mapping returned no records".into());
    }

    let mut groups: Vec<(String, Value, Vec<Value>)> = Vec::new();
    for (i, record) in records.into_iter().enumerate() {
        let record = record
            .as_object()
            .ok_or_else(|| format!("record {i} is not a map"))?;
        let mut resource = sorted(record.get("resource"), "resource", i)?;
        resource.insert(
            ORGANISATION_ATTRIBUTE.into(),
            Value::String(organisation.into()),
        );
        let resource: Map<String, Value> = resource
            .into_iter()
            .collect::<BTreeMap<_, _>>()
            .into_iter()
            .collect();
        let key = serde_json::to_string(&resource).unwrap_or_default();
        let log = log_record(record, observed, test, i)?;
        match groups.iter_mut().find(|(k, _, _)| *k == key) {
            Some((_, _, logs)) => logs.push(log),
            None => groups.push((key, Value::Object(resource), vec![log])),
        }
    }

    let resource_logs: Vec<Value> = groups
        .into_iter()
        .map(|(_, resource, logs)| {
            json!({
                "resource": { "attributes": key_values(resource.as_object().expect("built as a map")) },
                "scopeLogs": [{ "scope": { "name": SCOPE_NAME }, "logRecords": logs }],
            })
        })
        .collect();
    Ok(json!({ "resourceLogs": resource_logs }))
}

fn sorted(value: Option<&Value>, field: &str, i: usize) -> Result<Map<String, Value>, String> {
    match value {
        None | Some(Value::Null) => Ok(Map::new()),
        Some(Value::Object(m)) => {
            let ordered: BTreeMap<_, _> = m.iter().collect();
            Ok(ordered
                .into_iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect())
        }
        Some(_) => Err(format!("record {i}: '{field}' must be a map")),
    }
}

fn log_record(
    record: &Map<String, Value>,
    observed: DateTime<Utc>,
    test: bool,
    i: usize,
) -> Result<Value, String> {
    let event_name = record
        .get("event_name")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("record {i} has no event_name"))?;
    let time = record
        .get("time")
        .and_then(Value::as_str)
        .ok_or_else(|| format!("record {i} has no time"))?;
    let time = DateTime::parse_from_rfc3339(time)
        .map_err(|e| format!("record {i}: time '{time}' is not RFC 3339: {e}"))?
        .with_timezone(&Utc);
    let severity = record
        .get("severity")
        .and_then(Value::as_str)
        .unwrap_or("INFO")
        .to_ascii_uppercase();

    let mut attributes = sorted(record.get("attributes"), "attributes", i)?;
    attributes.insert("event.name".into(), Value::String(event_name.into()));
    if test {
        attributes.insert("forest.test".into(), Value::Bool(true));
    }

    let mut log = json!({
        "timeUnixNano": nanos(time),
        "observedTimeUnixNano": nanos(observed),
        "severityNumber": severity_number(&severity),
        "severityText": severity,
        "eventName": event_name,
        "attributes": key_values(&attributes),
    });
    if let Some(body) = record.get("body").and_then(Value::as_str) {
        log["body"] = json!({ "stringValue": body });
    }
    Ok(log)
}

fn nanos(t: DateTime<Utc>) -> String {
    t.timestamp_nanos_opt().unwrap_or_default().to_string()
}

fn severity_number(text: &str) -> u8 {
    match text {
        "TRACE" => 1,
        "DEBUG" => 5,
        "WARN" | "WARNING" => 13,
        "ERROR" => 17,
        "FATAL" => 21,
        _ => 9,
    }
}

fn key_values(map: &Map<String, Value>) -> Vec<Value> {
    map.iter()
        .filter_map(|(k, v)| any_value(v).map(|value| json!({ "key": k, "value": value })))
        .collect()
}

fn any_value(v: &Value) -> Option<Value> {
    match v {
        Value::Null => None,
        Value::String(s) if s.is_empty() => None,
        Value::String(s) => Some(json!({ "stringValue": s })),
        Value::Bool(b) => Some(json!({ "boolValue": b })),
        Value::Number(n) if n.is_i64() || n.is_u64() => Some(json!({ "intValue": n.to_string() })),
        Value::Number(n) => Some(json!({ "doubleValue": n.as_f64() })),
        other => Some(json!({ "stringValue": other.to_string() })),
    }
}
