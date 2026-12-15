use super::Backends;

#[test]
fn duplicate_json_members_cannot_hide_a_declaration() {
    for text in [
        r#"{"terraform":{"backend":{"local":{}}},"terraform":{"backend":{"http":{}}}}"#,
        r#"{"terraform":{"backend":{"local":{}},"backend":{"http":{}}}}"#,
        r#"{"terraform":{"backend":{"http":{"address":"x"},"\u0068ttp":{}}}}"#,
        r#"{"locals":{"items":[{"key":0,"key":1}]}}"#,
    ] {
        assert!(
            Backends::default().inspect("main.tofu.json", text).is_err(),
            "{text}"
        );
    }
}

#[test]
fn distinct_objects_can_reuse_keys_without_hiding_the_http_backend() {
    let mut b = Backends::default();
    b.inspect(
        "main.tf.json",
        r#"{
        "terraform":{"backend":{"http":{}}},
        "locals":{"items":[{"key":0},{"key":[true,null,-1,1.2,"text"]}]}
    }"#,
    )
    .unwrap();
    b.require_http().unwrap();
    let err = b
        .inspect(
            "child/main.tofu.json",
            r#"{"terraform":{"backend":{"http":{}}}}"#,
        )
        .unwrap_err();
    assert!(err.to_string().contains("backend in a child module"));
}

#[test]
fn json_overrides_must_not_hide_all_changes_in_lifecycle_blocks() {
    for text in [
        r#"{"resource":{"a":{"b":{"lifecycle":{"ignore_changes":"all"}}}}}"#,
        r#"{"resource":[{"a":[{"b":[{"lifecycle":[{"ignore_changes":"all"}]}]}]}]}"#,
        r#"{"resource":{"a":{"b":{"lifecycle":{"ignore_changes":["*"]}}}}}"#,
        r#"{"import":[{"id":"old"}]}"#,
    ] {
        assert!(
            Backends::default()
                .inspect("restore_override.tf.json", text)
                .is_err(),
            "{text}"
        );
    }
    Backends::default()
        .inspect(
            "restore_lifecycle_override.tofu.json",
            r#"{
        "resource":[{"a":[{"b":[{"lifecycle":[{"ignore_changes":["tags"]}]}]}]}]
    }"#,
        )
        .unwrap();
}
