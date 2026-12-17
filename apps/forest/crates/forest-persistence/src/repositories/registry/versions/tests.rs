use std::cmp::Ordering;

use super::{compare_versions, pick_latest_version};

fn sorted_desc(versions: &[&str]) -> Vec<String> {
    let mut v: Vec<String> = versions.iter().map(|s| s.to_string()).collect();
    v.sort_by(|a, b| compare_versions(b, a));
    v
}

#[test]
fn a_prerelease_does_not_break_ordering() {
    assert_eq!(
        sorted_desc(&["0.1.7", "0.1.8", "0.1.7-ci.1", "0.1.6"]),
        vec!["0.1.8", "0.1.7", "0.1.7-ci.1", "0.1.6"],
    );
}

#[test]
fn a_prerelease_sorts_below_its_release() {
    assert_eq!(compare_versions("0.1.8-rc.1", "0.1.8"), Ordering::Less);
    assert_eq!(
        compare_versions("1.0.0-alpha", "1.0.0-beta"),
        Ordering::Less
    );
}

#[test]
fn a_prerelease_still_outranks_the_previous_release() {
    assert_eq!(compare_versions("0.1.8-rc.1", "0.1.7"), Ordering::Greater);
}

#[test]
fn double_digit_segments_compare_numerically_not_lexically() {
    assert_eq!(sorted_desc(&["0.1.9", "0.1.10"]), vec!["0.1.10", "0.1.9"]);
    assert_eq!(sorted_desc(&["0.9.0", "0.10.0"]), vec!["0.10.0", "0.9.0"]);
}

#[test]
fn latest_version_prefers_a_stable_release_over_a_higher_prerelease() {
    let versions = ["0.1.7", "0.1.8", "0.2.0-rc.1"];
    assert_eq!(pick_latest_version(versions.into_iter()).unwrap(), "0.1.8");
}

#[test]
fn latest_version_falls_back_when_only_prereleases_exist() {
    let versions = ["0.1.0-rc.1", "0.1.0-rc.2"];
    assert_eq!(
        pick_latest_version(versions.into_iter()).unwrap(),
        "0.1.0-rc.2"
    );
}

#[test]
fn latest_version_is_the_highest_stable_not_merely_the_first() {
    let versions = ["0.1.10", "0.1.9", "0.1.2"];
    assert_eq!(pick_latest_version(versions.into_iter()).unwrap(), "0.1.10");
}

#[test]
fn latest_version_of_nothing_is_nothing() {
    assert!(pick_latest_version(std::iter::empty()).is_none());
}

#[test]
fn build_metadata_breaks_ties_deterministically() {
    assert_eq!(
        compare_versions("1.0.0+build.1", "1.0.0"),
        Ordering::Greater
    );
    assert_eq!(compare_versions("1.0.0", "1.0.0"), Ordering::Equal);
}

#[test]
fn unparseable_versions_sort_below_and_never_panic() {
    assert_eq!(compare_versions("not-a-version", "0.1.0"), Ordering::Less);
    assert_eq!(
        compare_versions("0.1.0", "not-a-version"),
        Ordering::Greater
    );
    assert_eq!(compare_versions("latest", "latest"), Ordering::Equal);
    assert_eq!(
        sorted_desc(&["0.1.0", "latest", "0.2.0"]),
        vec!["0.2.0", "0.1.0", "latest"],
    );
}

#[test]
fn the_latest_of_a_realistic_history_is_the_highest_release() {
    let history = ["0.1.5", "0.1.6", "0.1.7", "0.1.7-ci.1", "0.1.8"];
    let latest = history
        .iter()
        .copied()
        .max_by(|a, b| compare_versions(a, b))
        .unwrap();
    assert_eq!(latest, "0.1.8");
}
