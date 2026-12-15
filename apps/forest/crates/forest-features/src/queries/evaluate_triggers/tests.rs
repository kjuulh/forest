use forest_domain::triggers::MatchValue::{Known, Pending};

use super::*;

fn registered() -> TriggerRecord {
    TriggerRecord {
        id: Uuid::from_u128(1),
        project_id: Uuid::from_u128(2),
        name: "rollout".into(),
        enabled: true,
        branch_pattern: Some("^main$".into()),
        title_pattern: Some("^release: ".into()),
        author_pattern: Some("^automation$".into()),
        commit_message_pattern: None,
        source_type_pattern: Some("^github$".into()),
        target_environments: vec!["dev".into(), "prod".into()],
        target_destinations: vec!["native".into()],
        force_release: true,
        use_pipeline: true,
        created_at: Default::default(),
        updated_at: Default::default(),
    }
}

fn awaiting_squash() -> MatchValues<'static> {
    MatchValues {
        branch: Known(Some("main")),
        title: Pending,
        author: Pending,
        commit_message: Pending,
        source_type: Known(Some("github")),
    }
}

#[test]
fn pending_merge_facts_are_conditional_not_a_false_non_match() {
    let row = preview_trigger(registered(), awaiting_squash());
    assert_eq!(
        row.status,
        TriggerPreviewStatus::Conditional(vec![MatchField::Title, MatchField::Author])
    );
    assert_eq!(row.targets.target_environments, ["dev", "prod"]);
    assert_eq!(row.targets.target_destinations, ["native"]);
    assert!(row.targets.force_release && row.targets.use_pipeline);
}

#[test]
fn a_known_absence_or_later_known_mismatch_is_definitive() {
    let absent = MatchValues {
        title: Known(None),
        ..awaiting_squash()
    };
    assert_eq!(
        preview_trigger(registered(), absent).status,
        TriggerPreviewStatus::NotMatched(MatchField::Title)
    );
    let wrong = MatchValues {
        source_type: Known(Some("different")),
        ..awaiting_squash()
    };
    assert_eq!(
        preview_trigger(registered(), wrong).status,
        TriggerPreviewStatus::NotMatched(MatchField::SourceType)
    );
}

#[test]
fn disabled_and_invalid_triggers_are_distinct_safe_outcomes() {
    let mut trigger = registered();
    trigger.author_pattern = Some("[sensitive-broken-pattern".into());
    let invalid = preview_trigger(trigger.clone(), awaiting_squash());
    assert_eq!(
        invalid.status,
        TriggerPreviewStatus::InvalidPattern(MatchField::Author)
    );
    assert!(!format!("{:?}", invalid.status).contains("sensitive"));
    trigger.enabled = false;
    assert_eq!(
        preview_trigger(trigger, awaiting_squash()).status,
        TriggerPreviewStatus::Disabled
    );
}

#[test]
fn supplying_actual_merge_facts_matches_the_live_engine() {
    let live = AnnotationMatchData {
        branch: Some("main".into()),
        title: "release: rollout".into(),
        author: Some("automation".into()),
        commit_message: Some("merge details".into()),
        source_type: Some("github".into()),
    };
    let registered = registered();
    let (patterns, _) = registered.clone().into_match_parts();
    let preview = preview_trigger(registered, (&live).into());
    assert!(forest_domain::triggers::matches_trigger(&patterns, &live).0);
    assert_eq!(preview.status, TriggerPreviewStatus::Matched);
}
