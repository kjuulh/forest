//! Asking a destination type about metadata (validate it, name its sensitive
//! keys) outside a release.
//!
//! A type that reaches a backend for that, like forest/generic calling its
//! provider's `Describe`, names the metadata keys it connects with. When one of
//! those holds a `secret://` reference, the backend needs the credential and not
//! the reference, so it is resolved first, the same way a release resolves it.
//! Only those keys are resolved, and only in a copy: the stored metadata keeps
//! the reference.

use std::collections::HashMap;

use anyhow::Context;
use forest_models::{Destination, DestinationType, SecretReference};

use crate::{destinations::DestinationService, secrets::SecretStore};

/// The destination a question is about. Resolves are audited against it.
pub struct Target<'a> {
    pub organisation: &'a str,
    pub name: &'a str,
    pub environment: &'a str,
}

impl<'a> Target<'a> {
    pub fn new(organisation: &'a str, name: &'a str, environment: &'a str) -> Self {
        Self {
            organisation,
            name,
            environment,
        }
    }
}

/// Validates `metadata` for `svc` and returns the sensitive keys it declares,
/// both against metadata whose connection keys are resolved.
pub async fn validate_and_sensitive_keys(
    store: &SecretStore,
    svc: &DestinationService,
    target: &Target<'_>,
    metadata: &HashMap<String, String>,
) -> anyhow::Result<Vec<String>> {
    let resolved = resolve_connection_keys(store, svc.connection_keys(), target, metadata).await?;
    svc.validate_metadata(&resolved)
        .await
        .context("invalid destination metadata")?;
    svc.metadata_sensitive_keys(&resolved)
        .await
        .context("read destination sensitive metadata schema")
}

/// The sensitive keys `svc` declares for `metadata`, asked with its
/// connection keys resolved.
pub async fn sensitive_keys(
    store: &SecretStore,
    svc: &DestinationService,
    target: &Target<'_>,
    metadata: &HashMap<String, String>,
) -> anyhow::Result<Vec<String>> {
    let resolved = resolve_connection_keys(store, svc.connection_keys(), target, metadata).await?;
    svc.metadata_sensitive_keys(&resolved).await
}

/// A copy of `metadata` with every key in `keys` that holds a `secret://`
/// reference replaced by its value. Other keys, references or not, are copied
/// unchanged.
pub async fn resolve_connection_keys(
    store: &SecretStore,
    keys: &[&str],
    target: &Target<'_>,
    metadata: &HashMap<String, String>,
) -> anyhow::Result<HashMap<String, String>> {
    let referenced: HashMap<String, String> = metadata
        .iter()
        .filter(|(key, value)| keys.contains(&key.as_str()) && SecretReference::is_reference(value))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    if referenced.is_empty() {
        return Ok(metadata.clone());
    }
    let mut connection = Destination {
        organisation: target.organisation.to_string(),
        name: target.name.to_string(),
        environment: target.environment.to_string(),
        metadata: referenced,
        sensitive_keys: Vec::new(),
        destination_type: DestinationType {
            organisation: String::new(),
            name: String::new(),
            version: 0,
            description: String::new(),
            fields: Vec::new(),
        },
    };
    let purpose = format!("describe:destination:{}", target.name);
    crate::secret_refs::resolve_destination(store, &mut connection, None, &purpose).await?;
    let mut resolved = metadata.clone();
    resolved.extend(connection.metadata);
    Ok(resolved)
}

#[cfg(test)]
#[path = "destination_connection_tests.rs"]
mod tests;
