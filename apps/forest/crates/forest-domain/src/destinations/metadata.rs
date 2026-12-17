use std::collections::HashMap;

use uuid::Uuid;

pub const RELEASE_PROJECT: &str = "forest_release_project_id";

pub fn release_project(metadata: &HashMap<String, String>) -> Result<Option<Uuid>, &'static str> {
    let Some(value) = metadata.get(RELEASE_PROJECT) else {
        return Ok(None);
    };
    Uuid::parse_str(value)
        .ok()
        .filter(|id| {
            !id.is_nil()
                && id.hyphenated().encode_lower(&mut Uuid::encode_buffer()) == value.as_str()
        })
        .map(Some)
        .ok_or("forest_release_project_id requires a canonical project UUID")
}

pub fn reject_native_private_inputs(
    organisation: &str,
    name: &str,
    metadata: &HashMap<String, String>,
) -> Result<(), &'static str> {
    let private = match (organisation, name) {
        ("understory", "platform-dev") => "linear_agent_oauth_credentials",
        ("understory", "core-prod") => "incident_io_endpoint",
        _ => return Ok(()),
    };
    if metadata.contains_key(private) {
        return Err(
            "native_preview_private_input: use the destination's private plan inputs grant",
        );
    }
    Ok(())
}
