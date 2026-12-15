use connectrpc::{ConnectError, ErrorDetail};
use forest_domain::releases::projection_settings::{Overrides, Snapshot, Values};
use forest_persistence::repositories::projection_settings::ChangeError;
use forest_release_intents_proto::forest::v1 as wire;

pub fn to_proto(snapshot: Snapshot, overrides: Overrides) -> wire::ProjectionSettings {
    wire::ProjectionSettings {
        revision: snapshot.revision,
        desired: Some(values(snapshot.values)).into(),
        effective: Some(values(overrides.resolve(snapshot))).into(),
        overrides: Some(wire::ProjectionSettingsOverrides {
            generation: overrides.generation,
            strong_reads: overrides.strong_reads,
            activate: overrides.activate,
            disabled: overrides.disabled,
            ..Default::default()
        })
        .into(),
        ..Default::default()
    }
}

pub fn from_proto(values: &wire::ProjectionSettingsValuesView<'_>) -> Values {
    Values {
        generation: values.generation,
        strong_reads: values.strong_reads,
        activate: values.activate,
    }
}

fn values(values: Values) -> wire::ProjectionSettingsValues {
    wire::ProjectionSettingsValues {
        generation: values.generation,
        strong_reads: values.strong_reads,
        activate: values.activate,
        ..Default::default()
    }
}

pub fn to_connect_error(error: ChangeError) -> ConnectError {
    let (error, reason) = match error {
        ChangeError::Conflict => (
            ConnectError::aborted(
                "projection settings changed; read the current revision before setting again",
            ),
            "projection_settings_conflict",
        ),
        ChangeError::Invalid(message) => (
            ConnectError::invalid_argument(message),
            "invalid_projection_settings",
        ),
        ChangeError::NotReady => (
            ConnectError::failed_precondition(
                "the projection generation has not reached its readiness barrier",
            ),
            "projection_generation_not_ready",
        ),
        ChangeError::Store(error) => {
            tracing::error!(%error, "projection settings store failed");
            (
                ConnectError::internal("could not access projection settings"),
                "projection_settings_store_failed",
            )
        }
    };
    error.with_detail(ErrorDetail::from_message(
        "forest.v1.ProjectionSettingsError",
        &wire::ProjectionSettingsError {
            reason: reason.into(),
            ..Default::default()
        },
    ))
}

#[cfg(test)]
mod tests;
