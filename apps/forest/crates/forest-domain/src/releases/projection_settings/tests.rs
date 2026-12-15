use super::*;

fn shadow(generation: i64) -> Values {
    Values {
        generation: Some(generation),
        ..Values::default()
    }
}

#[test]
fn environment_overrides_fields_but_cannot_transfer_activation_between_generations() {
    let desired = Values {
        generation: Some(3),
        strong_reads: false,
        activate: true,
    };
    let switch = Overrides {
        generation: Some(4),
        strong_reads: Some(true),
        ..Overrides::default()
    };
    assert_eq!(switch.effective(desired), shadow(4));
    assert_eq!(
        Overrides {
            activate: Some(true),
            ..switch
        }
        .effective(desired),
        Values {
            activate: true,
            ..shadow(4)
        }
    );
    assert_eq!(
        Overrides {
            generation: Some(3),
            activate: Some(false),
            strong_reads: Some(false),
            ..Overrides::default()
        }
        .effective(Values {
            strong_reads: true,
            ..desired
        }),
        Values {
            activate: false,
            ..desired
        }
    );
    assert_eq!(
        Overrides {
            generation: Some(3),
            ..Overrides::default()
        }
        .effective(desired),
        desired
    );
    assert_eq!(
        Overrides {
            disabled: true,
            activate: Some(true),
            ..switch
        }
        .effective(desired),
        Values::default()
    );
}

#[test]
fn a_reason_is_trimmed_and_bounded_in_bytes() {
    assert_eq!(reason("  first\n"), Ok("first"));
    for invalid in [
        " \u{2003}\n ".to_string(),
        "é".repeat(MAX_REASON_BYTES / 2 + 1),
    ] {
        assert_eq!(
            reason(&invalid),
            Err(Invalid("reason must be 1–512 bytes after trimming"))
        );
    }
}

#[test]
fn only_a_new_generation_is_reserved_and_only_activation_of_the_current_one_needs_readiness() {
    let current = shadow(6);
    assert_eq!(check(current, shadow(7)), Ok(Check::Reserve(7)));
    assert_eq!(
        check(
            current,
            Values {
                activate: true,
                ..current
            }
        ),
        Ok(Check::Ready(6))
    );
    assert_eq!(check(current, Values::default()), Ok(Check::None));
    assert_eq!(
        check(current, shadow(0)),
        Err(Invalid("generation must be positive"))
    );
    assert_eq!(
        check(
            current,
            Values {
                activate: true,
                ..Values::default()
            }
        ),
        Err(Invalid("activation requires a generation"))
    );
}

#[test]
fn a_reserved_generation_exceeds_every_earlier_one_and_starts_in_shadow() {
    assert_eq!(reserve(9, 0, Some(8), shadow(9)), Ok(9));
    for (highest, registered) in [(9, None), (0, Some(9)), (10, Some(3))] {
        assert_eq!(
            reserve(9, highest, registered, shadow(9)),
            Err(Invalid(
                "generation must exceed all previously reserved or registered generations"
            ))
        );
    }
    for values in [
        Values {
            activate: true,
            ..shadow(9)
        },
        Values {
            strong_reads: false,
            ..shadow(9)
        },
    ] {
        assert_eq!(
            reserve(9, 0, None, values),
            Err(Invalid(
                "a new generation must start in shadow mode with strong reads"
            ))
        );
    }
}

#[test]
fn the_stored_event_shape_and_type_stay_the_same() {
    use mire::EventTypeStatic;

    assert_eq!(
        SettingsChanged::EVENT_TYPE,
        "forest-projection-settings.settings-changed"
    );
    let event = SettingsChanged {
        values: Values {
            generation: Some(7),
            strong_reads: true,
            activate: false,
        },
        highest_generation: 7,
        reason: "start shadow".into(),
        actor_id: Uuid::nil(),
        actor_type: "service_account".into(),
        request_id: Some("req-1".into()),
        changed_at: "2026-12-15T12:00:00Z".parse().unwrap(),
    };
    assert_eq!(
        serde_json::to_value(&event).unwrap(),
        serde_json::json!({
            "values": {"generation": 7, "strong_reads": true, "activate": false},
            "highest_generation": 7,
            "reason": "start shadow",
            "actor_id": "00000000-0000-0000-0000-000000000000",
            "actor_type": "service_account",
            "request_id": "req-1",
            "changed_at": "2026-12-15T12:00:00Z"
        })
    );
    assert_eq!(
        (STREAM, CATEGORY),
        (
            "forest-projection-settings-release-intent-display",
            "forest-projection-settings"
        )
    );
}

fn at(revision: i64, values: Values) -> Snapshot {
    Snapshot { revision, values }
}

#[test]
fn with_no_settings_recorded_the_environment_decides_as_it_did_before() {
    let none = Snapshot::default();
    assert_eq!(
        Overrides::default().plan(none),
        Plan {
            values: Values {
                generation: None,
                strong_reads: false,
                activate: false,
            },
            strong_reads: false,
            keep_active: false,
        },
        "no flags: no worker, nothing forced"
    );
    let rebuild = Overrides {
        generation: Some(5),
        ..Overrides::default()
    };
    assert_eq!(
        rebuild.plan(none),
        Plan {
            values: Values {
                generation: Some(5),
                strong_reads: false,
                activate: false,
            },
            strong_reads: false,
            keep_active: true,
        },
        "a rebuild alone keeps the active generation serving"
    );
    assert_eq!(
        Overrides {
            activate: Some(true),
            ..rebuild
        }
        .plan(none)
        .values,
        Values {
            generation: Some(5),
            strong_reads: false,
            activate: true,
        }
    );
    assert!(
        Overrides {
            strong_reads: Some(true),
            ..rebuild
        }
        .plan(none)
        .strong_reads
    );
    assert_eq!(
        Overrides {
            activate: Some(true),
            ..Overrides::default()
        }
        .plan(none)
        .values,
        Values {
            generation: None,
            strong_reads: false,
            activate: false,
        },
        "activation without a generation activates nothing"
    );
    assert_eq!(
        Overrides {
            disabled: true,
            ..rebuild
        }
        .plan(none)
        .values,
        Values::default()
    );
}

#[test]
fn once_settings_exist_they_decide_and_serve_only_when_activated_without_strong_reads() {
    let serve = Values {
        generation: Some(4),
        strong_reads: false,
        activate: true,
    };
    let plan = Overrides::default().plan(at(2, serve));
    assert_eq!(
        plan,
        Plan {
            values: serve,
            strong_reads: false,
            keep_active: false,
        }
    );
    assert!(Overrides::default().plan(at(2, shadow(4))).strong_reads);
    assert!(
        Overrides::default()
            .plan(at(
                2,
                Values {
                    activate: false,
                    ..serve
                }
            ))
            .strong_reads
    );
}

fn stored(values: Values, highest_generation: i64) -> SettingsChanged {
    SettingsChanged {
        values,
        highest_generation,
        reason: "r".into(),
        actor_id: Uuid::nil(),
        actor_type: "service_account".into(),
        request_id: None,
        changed_at: "2026-12-15T12:00:00Z".parse().unwrap(),
    }
}

#[test]
fn a_stored_head_must_keep_the_settings_invariants() {
    assert_eq!(stored(shadow(3), 3).validate(), Ok(()));
    assert_eq!(stored(Values::default(), 3).validate(), Ok(()));
    for (head, message) in [
        (stored(shadow(0), 3), "generation must be positive"),
        (stored(shadow(-2), 3), "generation must be positive"),
        (
            stored(shadow(4), 3),
            "generation exceeds the reservation high-water",
        ),
        (
            stored(
                Values {
                    activate: true,
                    ..Values::default()
                },
                3,
            ),
            "activation requires a generation",
        ),
        (
            stored(Values::default(), -1),
            "the reservation high-water is negative",
        ),
    ] {
        assert_eq!(head.validate(), Err(Invalid(message)));
    }
}
