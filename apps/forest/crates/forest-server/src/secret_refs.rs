use std::{collections::HashMap, sync::Arc};

use forest_models::{Destination, SecretReference};
use zeroize::Zeroizing;

use crate::{
    destinations::logger::DestinationLogger,
    secrets::{SecretError, SecretStore},
};

const MASK: &str = "***";
const MIN_MASKED_LINE: usize = 4;

#[derive(Clone, Default)]
pub struct Masks(Arc<Vec<Zeroizing<String>>>);

impl Masks {
    pub fn new(values: impl IntoIterator<Item = Zeroizing<String>>) -> Self {
        let mut masks: Vec<Zeroizing<String>> = Vec::new();
        for value in values {
            if value.is_empty() {
                continue;
            }
            if value.contains('\n') {
                for line in value.lines().map(str::trim) {
                    if line.len() >= MIN_MASKED_LINE {
                        masks.push(Zeroizing::new(line.to_string()));
                    }
                }
            }
            masks.push(value);
        }
        masks.sort_by_key(|m| std::cmp::Reverse(m.len()));
        masks.dedup_by(|a, b| a.as_str() == b.as_str());
        Self(Arc::new(masks))
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn apply(&self, text: &str) -> String {
        let mut out = text.to_string();
        for mask in self.0.iter() {
            if out.contains(mask.as_str()) {
                out = out.replace(mask.as_str(), MASK);
            }
        }
        out
    }
}

pub struct Resolved {
    pub masks: Masks,
    pub keys: Vec<String>,
    used: Vec<(String, SecretReference, i64)>,
}

pub fn log_used(logger: &DestinationLogger, resolved: &Resolved) {
    for (key, reference, version) in &resolved.used {
        logger.log_stdout(&format!("forest: {key} = {reference} (version {version})"));
    }
}

pub fn release_purpose(release_id: uuid::Uuid, destination: &str) -> String {
    format!("release:{release_id}/destination:{destination}")
}

pub fn validate_metadata(
    organisation: &str,
    metadata: &HashMap<String, String>,
) -> Result<(), String> {
    let mut keys: Vec<&String> = metadata.keys().collect();
    keys.sort();
    for key in keys {
        reference_for(organisation, key, &metadata[key])?;
    }
    Ok(())
}

fn reference_for(
    organisation: &str,
    key: &str,
    value: &str,
) -> Result<Option<SecretReference>, String> {
    let Some(parsed) = SecretReference::parse(value) else {
        return Ok(None);
    };
    let reference = parsed.map_err(|e| format!("metadata key '{key}': {e}"))?;
    if reference.organisation != organisation {
        return Err(format!(
            "metadata key '{key}' refers to {reference}, which belongs to another organisation; \
             a destination in '{organisation}' may only use secrets of '{organisation}'"
        ));
    }
    Ok(Some(reference))
}

/// Overwrites each referenced metadata value in place with the plaintext, and
/// audits every resolve under `purpose`.
pub async fn resolve_destination(
    store: &SecretStore,
    destination: &mut Destination,
    purpose: &str,
) -> anyhow::Result<Resolved> {
    let mut refs: Vec<(String, SecretReference)> = Vec::new();
    for (key, value) in &destination.metadata {
        if let Some(reference) =
            reference_for(&destination.organisation, key, value).map_err(anyhow::Error::msg)?
        {
            refs.push((key.clone(), reference));
        }
    }
    refs.sort_by(|a, b| a.0.cmp(&b.0));

    let mut values = Vec::with_capacity(refs.len());
    let mut keys = Vec::with_capacity(refs.len());
    let mut used = Vec::with_capacity(refs.len());
    for (key, reference) in refs {
        let resolved = store
            .resolve(&reference.organisation, &reference.name, purpose)
            .await
            .map_err(|e| resolve_error(&key, &reference, e))?;
        destination
            .metadata
            .insert(key.clone(), resolved.value.as_str().to_string());
        values.push(resolved.value);
        used.push((key.clone(), reference, resolved.version));
        keys.push(key);
    }

    Ok(Resolved {
        masks: Masks::new(values),
        keys,
        used,
    })
}

fn resolve_error(key: &str, reference: &SecretReference, e: SecretError) -> anyhow::Error {
    match e {
        SecretError::NotFound(_) => anyhow::anyhow!(
            "metadata key '{key}' refers to {reference}, which does not exist; set it with \
             `forest secret set {} -o {}`",
            reference.name,
            reference.organisation
        ),
        SecretError::NotConfigured => anyhow::anyhow!(
            "metadata key '{key}' refers to {reference}, but this Forest server has no secret \
             store configured"
        ),
        e => anyhow::anyhow!("could not resolve {reference} for metadata key '{key}': {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn masks(values: &[&str]) -> Masks {
        Masks::new(values.iter().map(|v| Zeroizing::new(v.to_string())))
    }

    #[test]
    fn a_resolved_value_is_masked_wherever_it_appears() {
        let m = masks(&["s3cr3t-value"]);
        assert_eq!(
            m.apply("token=s3cr3t-value and again s3cr3t-value"),
            "token=*** and again ***"
        );
        assert_eq!(m.apply("nothing here"), "nothing here");
    }

    #[test]
    fn a_longer_value_is_masked_before_a_value_it_contains() {
        let m = masks(&["abc", "abcdef"]);
        assert_eq!(m.apply("x abcdef y abc"), "x *** y ***");
    }

    #[test]
    fn each_line_of_a_multi_line_value_is_masked_on_its_own() {
        let m = masks(&["-----BEGIN KEY-----\nAAAABBBBCCCC\n-----END KEY-----"]);
        assert_eq!(m.apply("line: AAAABBBBCCCC"), "line: ***");
    }

    #[test]
    fn an_empty_value_masks_nothing() {
        let m = masks(&[""]);
        assert!(m.is_empty());
        assert_eq!(m.apply("abc"), "abc");
    }

    #[test]
    fn a_reference_to_the_destinations_own_organisation_is_accepted() {
        let metadata = HashMap::from([
            (
                "forest_token".to_string(),
                "secret://acme/runs-token".to_string(),
            ),
            ("region".to_string(), "eu-west-1".to_string()),
        ]);
        assert_eq!(validate_metadata("acme", &metadata), Ok(()));
    }

    #[test]
    fn a_reference_to_another_organisation_is_refused() {
        let metadata = HashMap::from([(
            "forest_token".to_string(),
            "secret://other/runs-token".to_string(),
        )]);
        let err = validate_metadata("acme", &metadata).unwrap_err();
        assert!(err.contains("another organisation"), "{err}");
        assert!(err.contains("forest_token"), "{err}");
    }

    #[test]
    fn a_malformed_reference_is_refused_with_its_key() {
        let metadata = HashMap::from([("token".to_string(), "secret://acme".to_string())]);
        let err = validate_metadata("acme", &metadata).unwrap_err();
        assert!(err.starts_with("metadata key 'token'"), "{err}");
    }

    #[test]
    fn the_purpose_names_the_release_and_destination() {
        let id = uuid::Uuid::nil();
        assert_eq!(
            release_purpose(id, "prod"),
            format!("release:{id}/destination:prod")
        );
    }
}
