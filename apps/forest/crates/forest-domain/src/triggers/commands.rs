use regex::Regex;
use uuid::Uuid;

use super::{TriggerAggregate, TriggerEvent, TriggerPatterns, TriggerStatus, TriggerTargets};

/// What a trigger command can refuse with. The wording is the API's: clients and the tests read
/// these sentences, so a change to one is deliberate.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum TriggerError {
    #[error("trigger '{0}' already exists")]
    AlreadyExists(String),
    #[error(
        "at least one target_environment or target_destination is required (or use_pipeline=true)"
    )]
    NoTargets,
    #[error("invalid regex for {field}: {error}")]
    InvalidRegex { field: &'static str, error: String },
    #[error("trigger does not exist")]
    NotFound,
    #[error("trigger has been deleted")]
    Deleted,
    #[error("trigger is already deleted")]
    AlreadyDeleted,
}

/// The write side of a trigger. `Create` carries the id the feature generated, so nothing here
/// reads a clock or a random source.
pub enum TriggerCommand {
    Create {
        trigger_id: Uuid,
        project_id: Uuid,
        name: String,
        patterns: TriggerPatterns,
        targets: TriggerTargets,
        force_release: bool,
        use_pipeline: bool,
    },
    /// One command for the whole update: a toggled `enabled` and a configuration change have to be
    /// decided together, because they are saved together.
    Update {
        enabled: Option<bool>,
        patterns: Option<TriggerPatterns>,
        targets: Option<TriggerTargets>,
        force_release: Option<bool>,
        use_pipeline: Option<bool>,
    },
    Delete,
}

impl mire::Command for TriggerCommand {
    type Aggregate = TriggerAggregate;
    type Error = TriggerError;
    type Events = Vec<TriggerEvent>;

    fn handle(self, current: &TriggerAggregate) -> Result<Self::Events, Self::Error> {
        match self {
            TriggerCommand::Create {
                trigger_id,
                project_id,
                name,
                patterns,
                targets,
                force_release,
                use_pipeline,
            } => {
                if current.status == TriggerStatus::Active {
                    return Err(TriggerError::AlreadyExists(name));
                }
                validate_patterns(&patterns)?;
                if !use_pipeline
                    && targets.environments.is_empty()
                    && targets.destinations.is_empty()
                {
                    return Err(TriggerError::NoTargets);
                }
                Ok(vec![TriggerEvent::Created {
                    trigger_id,
                    project_id,
                    name,
                    patterns,
                    targets,
                    force_release,
                    use_pipeline,
                }])
            }
            TriggerCommand::Update {
                enabled,
                patterns,
                targets,
                force_release,
                use_pipeline,
            } => {
                // The status is checked where the legacy aggregate checked it: inside the toggle and
                // the configuration change, so an update with nothing to do decides nothing and the
                // store reads the row back instead, which is what it did then.
                let mut events = Vec::new();
                if let Some(enabled) = enabled
                    && enabled != current.enabled
                {
                    active_or(current.status)?;
                    events.push(TriggerEvent::EnabledToggled { enabled });
                }
                if patterns.is_some()
                    || targets.is_some()
                    || force_release.is_some()
                    || use_pipeline.is_some()
                {
                    active_or(current.status)?;
                    if let Some(p) = &patterns {
                        validate_patterns(p)?;
                    }
                    events.push(TriggerEvent::Updated {
                        patterns,
                        targets,
                        force_release,
                        use_pipeline,
                    });
                }
                Ok(events)
            }
            TriggerCommand::Delete => match current.status {
                TriggerStatus::NonExistent => Err(TriggerError::NotFound),
                TriggerStatus::Deleted => Err(TriggerError::AlreadyDeleted),
                TriggerStatus::Active => Ok(vec![TriggerEvent::Deleted]),
            },
        }
    }
}

/// The refusal a write other than `Delete` gives: a deleted trigger is gone, not deleted again.
fn active_or(status: TriggerStatus) -> Result<(), TriggerError> {
    match status {
        TriggerStatus::NonExistent => Err(TriggerError::NotFound),
        TriggerStatus::Deleted => Err(TriggerError::Deleted),
        TriggerStatus::Active => Ok(()),
    }
}

fn validate_patterns(patterns: &TriggerPatterns) -> Result<(), TriggerError> {
    validate_optional_regex(&patterns.branch, "branch_pattern")?;
    validate_optional_regex(&patterns.title, "title_pattern")?;
    validate_optional_regex(&patterns.author, "author_pattern")?;
    validate_optional_regex(&patterns.commit_message, "commit_message_pattern")?;
    validate_optional_regex(&patterns.source_type, "source_type_pattern")?;
    Ok(())
}

fn validate_optional_regex(
    pattern: &Option<String>,
    field: &'static str,
) -> Result<(), TriggerError> {
    if let Some(p) = pattern {
        Regex::new(p).map_err(|e| TriggerError::InvalidRegex {
            field,
            error: e.to_string(),
        })?;
    }
    Ok(())
}
