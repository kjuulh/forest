use std::collections::HashMap;

use super::*;

fn map(pairs: &[(&str, &str)]) -> HashMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

#[test]
fn replace_value_points_every_copy_at_the_reference() {
    let metadata = map(&[("token", "s3cr3t"), ("copy", "s3cr3t"), ("region", "eu")]);
    let update = replace_value(&metadata, "s3cr3t", "secret://org/tok");
    assert_eq!(
        update,
        map(&[("token", "secret://org/tok"), ("copy", "secret://org/tok")])
    );
}

#[test]
fn replace_value_leaves_other_keys_out_of_the_update() {
    let metadata = map(&[("region", "eu")]);
    assert!(replace_value(&metadata, "s3cr3t", "secret://org/tok").is_empty());
}

#[test]
fn stream_id_is_the_destination_stream() {
    let id = stream_id("org", "dest");
    assert!(
        id.ends_with(&destination::stream_key("org", "dest")),
        "{id}"
    );
    assert!(
        id.starts_with(<destination::DestinationAggregate as mire::Aggregate>::stream_category())
    );
}
