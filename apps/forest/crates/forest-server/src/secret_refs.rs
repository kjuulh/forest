use std::{collections::HashMap, sync::Arc};

use forest_infrastructure::ports::terraform::reader;
use forest_models::{Destination, SecretReference, secret_policy::SecretUse};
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

pub fn raw_credential_warnings(
    organisation: &str,
    destination: &str,
    metadata: &HashMap<String, String>,
) -> Vec<String> {
    let mut keys: Vec<&String> = metadata
        .iter()
        .filter(|(key, value)| {
            !value.is_empty()
                && !SecretReference::is_reference(value)
                && forest_models::sensitive_key::looks_sensitive(key)
        })
        .map(|(key, _)| key)
        .collect();
    keys.sort();
    keys.into_iter()
        .map(|key| {
            format!(
                "metadata key '{key}' looks like a credential and holds a raw value, which stays \
                 in the destination's history. Move it into an organisation secret: \
                 `forest destination metadata move-to-secret --name {destination} --key {key} \
                 --secret <name> -o {organisation}`, then rotate the credential"
            )
        })
        .collect()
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

/// Check the raw destination, before dispatch or any substitution. A generic
/// reference could otherwise produce the same text as an approved literal.
pub(crate) fn validate_preview(destination: &Destination) -> anyhow::Result<()> {
    if !destination.metadata.contains_key(reader::KEY) {
        return Ok(());
    }
    let kind = &destination.destination_type;
    anyhow::ensure!(
        kind.organisation == "forest" && kind.name == "terraform" && kind.version == 1,
        "invalid native preview destination"
    );
    validate_preview_metadata(&destination.metadata)
}

pub(crate) fn validate_preview_metadata(metadata: &HashMap<String, String>) -> anyhow::Result<()> {
    anyhow::ensure!(
        metadata
            .get(reader::KEY)
            .is_some_and(|mode| mode == "required"),
        "invalid native preview destination"
    );
    anyhow::ensure!(
        !metadata.values().any(|v| SecretReference::is_reference(v)),
        "native preview metadata must not contain secret references"
    );
    Ok(())
}

/// Replace every destination credential with only the approved read-only
/// HubSpot plan grant. A preview never resolves or forwards the deploy secret.
pub async fn resolve_hubspot_preview(
    store: &SecretStore,
    destination: &mut Destination,
    project: &str,
    preview: &forest_domain::pr_preview::HubspotPreview,
    purpose: &str,
) -> anyhow::Result<Resolved> {
    preview
        .validate_route(
            &destination.organisation,
            project,
            &destination.name,
            &destination.environment,
        )
        .map_err(anyhow::Error::msg)?;
    let mut kept = HashMap::new();
    for (key, value) in &destination.metadata {
        match key.as_str() {
            "hubspot_access_token" => {
                if !SecretReference::parse(value).is_some_and(|reference| reference.is_ok()) {
                    anyhow::bail!(
                        "preview destination must reference the approved HubSpot plan grant"
                    );
                }
            }
            "terraform_lock_file" | "tf_parallelism" => {
                kept.insert(key.clone(), value.clone());
            }
            _ => anyhow::bail!(
                "destination metadata key '{key}' is not allowed for a pull request preview"
            ),
        }
    }
    destination.metadata = kept;
    let secret = store
        .resolve_hubspot_preview_reader(purpose)
        .await
        .map_err(|e| {
            resolve_error(
                "hubspot_access_token",
                &SecretReference::new("understory", reader::hubspot::READER_SECRET),
                e,
            )
        })?;
    destination.metadata.insert(
        "hubspot_access_token".to_string(),
        secret.value.as_str().to_string(),
    );
    let used = vec![(
        "hubspot_access_token".to_string(),
        SecretReference::new("understory", reader::hubspot::READER_SECRET),
        secret.version,
    )];
    Ok(Resolved {
        masks: Masks::new([secret.value]),
        keys: vec!["hubspot_access_token".to_string()],
        used,
    })
}

/// Overwrites each referenced metadata value in place with the plaintext, and
/// audits every resolve under `purpose`. `project` is checked against the
/// secrets' `project:` selectors; `None` matches none of them.
pub async fn resolve_destination(
    store: &SecretStore,
    destination: &mut Destination,
    project: Option<&str>,
    purpose: &str,
) -> anyhow::Result<Resolved> {
    if destination.metadata.contains_key(reader::KEY) {
        validate_preview(destination)?;
        return Ok(Resolved {
            masks: Masks::default(),
            keys: vec![],
            used: vec![],
        });
    }
    let used_by = SecretUse {
        destination: Some(destination.name.clone()),
        environment: Some(destination.environment.clone()),
        project: project.map(str::to_string),
        integration: None,
    };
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
            .resolve(&reference.organisation, &reference.name, purpose, &used_by)
            .await
            .map_err(|e| resolve_error(&key, &reference, e))?;
        let value = match &reference.key {
            Some(field) => select_key(&resolved.value, field).map_err(|why| {
                anyhow::anyhow!("metadata key '{key}' refers to {reference}, but {why}")
            })?,
            None => resolved.value,
        };
        destination
            .metadata
            .insert(key.clone(), value.as_str().to_string());
        values.push(value);
        used.push((key.clone(), reference, resolved.version));
        keys.push(key);
    }

    Ok(Resolved {
        masks: Masks::new(values),
        keys,
        used,
    })
}

/// One top-level string field of a JSON-object value. Anything else fails, so
/// a typo never reaches a destination as an empty or structured value.
fn select_key(value: &str, field: &str) -> Result<Zeroizing<String>, String> {
    let parsed: serde_json::Value = serde_json::from_str(value)
        .map_err(|_| "the secret's value is not a JSON object".to_string())?;
    let object = parsed
        .as_object()
        .ok_or_else(|| "the secret's value is not a JSON object".to_string())?;
    match object.get(field) {
        Some(serde_json::Value::String(selected)) => Ok(Zeroizing::new(selected.clone())),
        Some(_) => Err(format!("its field '{field}' is not a string")),
        None => Err(format!("it has no field '{field}'")),
    }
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
        e @ (SecretError::Denied { .. } | SecretError::Disabled { .. }) => {
            anyhow::anyhow!("metadata key '{key}' refers to {reference}, but {e}")
        }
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
    fn a_key_selects_one_string_field_of_a_json_object() {
        let value = r#"{"access_key":"AKIAEXAMPLE","secret_key":"not-a-real-key","n":1}"#;
        assert_eq!(
            select_key(value, "secret_key").unwrap().as_str(),
            "not-a-real-key"
        );
    }

    #[test]
    fn a_missing_field_a_non_string_or_a_non_object_fails() {
        let value = r#"{"a":"x","n":1,"o":{"b":"y"}}"#;
        assert!(
            select_key(value, "missing")
                .unwrap_err()
                .contains("no field 'missing'")
        );
        assert!(select_key(value, "n").unwrap_err().contains("not a string"));
        assert!(select_key(value, "o").unwrap_err().contains("not a string"));
        for not_an_object in ["plain-token", "[\"a\"]", "\"a\"", ""] {
            assert!(
                select_key(not_an_object, "a")
                    .unwrap_err()
                    .contains("not a JSON object"),
                "{not_an_object}"
            );
        }
    }

    #[test]
    fn the_failure_never_contains_the_value() {
        let value = r#"{"other":"do-not-print-this"}"#;
        let err = select_key(value, "secret_key").unwrap_err();
        assert!(!err.contains("do-not-print-this"), "{err}");
        let err = select_key("do-not-print-this", "k").unwrap_err();
        assert!(!err.contains("do-not-print-this"), "{err}");
    }

    #[test]
    fn a_reference_with_a_key_is_accepted_in_metadata() {
        let metadata = HashMap::from([(
            "aws_secret_access_key".to_string(),
            "secret://acme/deployer#secret_key".to_string(),
        )]);
        assert_eq!(validate_metadata("acme", &metadata), Ok(()));
    }

    #[test]
    fn a_raw_value_under_a_credential_key_is_warned_about_once() {
        let metadata = HashMap::from([
            ("git_token".to_string(), "not-a-real-token".to_string()),
            ("forest_token".to_string(), "secret://acme/runs".to_string()),
            ("api_key".to_string(), String::new()),
            ("region".to_string(), "eu-west-1".to_string()),
        ]);
        let warnings = raw_credential_warnings("acme", "prod", &metadata);
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(warnings[0].contains("'git_token'"), "{}", warnings[0]);
        assert!(
            warnings[0].contains("move-to-secret --name prod --key git_token"),
            "{}",
            warnings[0]
        );
        assert!(!warnings[0].contains("not-a-real-token"), "{}", warnings[0]);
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
