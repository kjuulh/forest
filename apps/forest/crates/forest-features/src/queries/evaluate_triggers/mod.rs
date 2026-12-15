//! Live trigger evaluation and a read-only explanation of possible matches.
//! Callers must resolve and authorise the project before either read.

use forest_domain::triggers::{
    AnnotationMatchData, MatchField, MatchValues, TriggerEvaluation, TriggerMatch, evaluate_trigger,
};
use forest_persistence::repositories::triggers::{TriggerRecord, Triggers};
use uuid::Uuid;

pub struct PreviewedTrigger {
    pub targets: TriggerMatch,
    pub status: TriggerPreviewStatus,
}

#[derive(Debug, PartialEq, Eq)]
pub enum TriggerPreviewStatus {
    Disabled,
    Matched,
    NotMatched(MatchField),
    Conditional(Vec<MatchField>),
    InvalidPattern(MatchField),
}

#[derive(Clone)]
pub struct EvaluateTriggers {
    triggers: Triggers,
}

impl EvaluateTriggers {
    pub fn new(triggers: Triggers) -> Self {
        Self { triggers }
    }

    pub async fn handle(
        &self,
        project_id: &Uuid,
        data: &AnnotationMatchData,
    ) -> anyhow::Result<Vec<TriggerMatch>> {
        self.triggers.evaluate(project_id, data).await
    }

    /// The registered trigger set, including disabled triggers, in name order.
    /// This does not resolve presets, policies, destinations or pipeline stages.
    pub async fn preview(
        &self,
        project_id: &Uuid,
        values: MatchValues<'_>,
    ) -> anyhow::Result<Vec<PreviewedTrigger>> {
        Ok(self
            .triggers
            .list(project_id)
            .await?
            .into_iter()
            .map(|trigger| preview_trigger(trigger, values))
            .collect())
    }
}

fn preview_trigger(trigger: TriggerRecord, values: MatchValues<'_>) -> PreviewedTrigger {
    let enabled = trigger.enabled;
    let (patterns, targets) = trigger.into_match_parts();
    let status = if enabled {
        match evaluate_trigger(&patterns, values) {
            TriggerEvaluation::Matched => TriggerPreviewStatus::Matched,
            TriggerEvaluation::NotMatched(field) => TriggerPreviewStatus::NotMatched(field),
            TriggerEvaluation::Conditional(fields) => TriggerPreviewStatus::Conditional(fields),
            TriggerEvaluation::Invalid(field, _) => TriggerPreviewStatus::InvalidPattern(field),
        }
    } else {
        TriggerPreviewStatus::Disabled
    };
    PreviewedTrigger { targets, status }
}

#[cfg(test)]
mod tests;
