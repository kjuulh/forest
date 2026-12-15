use serde_json::json;

use super::*;

#[test]
fn requires_project_regex_all_nested_metadata_and_all_tags() {
    let selector = ProjectSelector {
        name_regex: Some("^api-".into()),
        metadata_match: BTreeMap::from([("team.domain".into(), "payments".into())]),
        tags: vec!["backend".into(), "pci".into()],
        ..Default::default()
    };
    let metadata = json!({"team":{"domain":"payments"},"tags":["backend","pci",7]});
    assert!(selector.matches("api-orders", &metadata).unwrap());
    assert!(!selector.matches("frontend-orders", &metadata).unwrap());
    assert!(
        !selector
            .matches(
                "api-orders",
                &json!({"team":{"domain":7},"tags":["backend","pci"]})
            )
            .unwrap()
    );
    assert!(
        !selector
            .matches(
                "api-orders",
                &json!({"team":{"domain":"payments"},"tags":["backend"]})
            )
            .unwrap()
    );
}

#[test]
fn an_exclusion_wins_before_evaluating_a_saved_regex() {
    let selector = ProjectSelector {
        include_projects: vec!["api-orders".into()],
        exclude_projects: vec!["api-orders".into()],
        name_regex: Some("[invalid".into()),
        ..Default::default()
    };
    assert!(!selector.matches("api-orders", &json!({})).unwrap());
    assert!(!selector.matches("unlisted", &json!({})).unwrap());
    let applicable = ProjectSelector {
        exclude_projects: vec![],
        ..selector
    };
    assert!(applicable.matches("api-orders", &json!({})).is_err());
}

#[test]
fn replacing_manifest_metadata_changes_preset_membership_without_a_tag_union() {
    let base = json!({"tags":"backend, pci, "});
    let candidate = json!({"tags":["backend", "new"]});
    let old = ProjectSelector {
        tags: vec!["pci".into()],
        ..Default::default()
    };
    let new = ProjectSelector {
        tags: vec!["new".into()],
        ..Default::default()
    };
    assert!(old.matches("api-orders", &base).unwrap());
    assert!(!new.matches("api-orders", &base).unwrap());
    assert!(!old.matches("api-orders", &candidate).unwrap());
    assert!(new.matches("api-orders", &candidate).unwrap());
    assert!(!new.matches("api-orders", &json!({})).unwrap());
}

#[test]
fn older_stored_selectors_with_omitted_fields_still_match() {
    let selector: ProjectSelector = serde_json::from_value(json!({"tags":["backend"]})).unwrap();
    assert!(
        selector
            .matches("api-orders", &json!({"tags":["backend"]}))
            .unwrap()
    );
    assert_eq!(
        serde_json::to_value(selector).unwrap(),
        json!({
            "include_projects":[], "exclude_projects":[], "name_regex":null,
            "metadata_match":{}, "tags":["backend"],
        })
    );
}
