//! Moving a metadata value into a secret also removes it from the
//! destination's history (its event stream); see `destination_history`.

use std::collections::HashMap;

use forest_grpc_interface::*;

use crate::accepttest::destination_secret_references::{VALUE, an_org, authed, terraform_type};

const EARLIER: &str = "fake-earlier-token-fedcba9876543210";

async fn history(org: &super::destination_secret_references::Org, name: &str) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT data::text FROM es_events WHERE stream_id = $1 ORDER BY stream_version",
    )
    .bind(forest_server::destination_history::stream_id(
        &org.name, name,
    ))
    .fetch_all(&org.fx.db)
    .await
    .expect("read history")
}

#[tokio::test(flavor = "multi_thread")]
async fn moving_a_value_into_a_secret_scrubs_it_from_the_destination_history() {
    let org = an_org().await;
    org.create_destination(
        "scrub-me",
        terraform_type(),
        HashMap::from([
            ("forest_token".to_string(), EARLIER.to_string()),
            ("region".to_string(), "eu-west-1".to_string()),
        ]),
        vec!["forest_token".into()],
    )
    .await
    .expect("create destination");
    org.fx
        .destinations()
        .update_destination(authed(
            &org.admin,
            UpdateDestinationRequest {
                organisation: org.name.clone(),
                name: "scrub-me".into(),
                metadata: HashMap::from([
                    ("forest_token".to_string(), VALUE.to_string()),
                    ("copy_of_token".to_string(), VALUE.to_string()),
                ]),
                merge_metadata: true,
                ..Default::default()
            },
        ))
        .await
        .expect("update destination");
    let before = history(&org, "scrub-me").await.join("\n");
    assert!(
        before.contains(VALUE) && before.contains(EARLIER),
        "{before}"
    );

    org.fx
        .destinations()
        .move_destination_metadata_to_secret(authed(
            &org.admin,
            MoveDestinationMetadataToSecretRequest {
                organisation: org.name.clone(),
                name: "scrub-me".into(),
                key: "forest_token".into(),
                secret: "scrubbed-token".into(),
                overwrite: false,
            },
        ))
        .await
        .expect("move the value");

    let reference = format!("secret://{}/scrubbed-token", org.name);
    let after = history(&org, "scrub-me").await;
    assert!(after.len() >= 3, "the move is recorded: {after:?}");
    for event in &after {
        assert!(
            !event.contains(VALUE),
            "moved value left in history: {event}"
        );
        assert!(
            !event.contains(EARLIER),
            "earlier version left in history: {event}"
        );
    }
    assert!(after.iter().all(|e| e.contains("eu-west-1")), "{after:?}");

    let listed = org.destination("scrub-me").await;
    assert_eq!(listed.metadata["forest_token"], reference);
    assert_eq!(listed.metadata["copy_of_token"], reference);
    assert_eq!(listed.metadata["region"], "eu-west-1");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_scrub_leaves_other_destinations_alone() {
    let org = an_org().await;
    for name in ["scrub-one", "keep-other"] {
        org.create_destination(
            name,
            terraform_type(),
            HashMap::from([("forest_token".to_string(), VALUE.to_string())]),
            vec!["forest_token".into()],
        )
        .await
        .expect("create destination");
    }

    org.fx
        .destinations()
        .move_destination_metadata_to_secret(authed(
            &org.admin,
            MoveDestinationMetadataToSecretRequest {
                organisation: org.name.clone(),
                name: "scrub-one".into(),
                key: "forest_token".into(),
                secret: "only-one".into(),
                overwrite: false,
            },
        ))
        .await
        .expect("move the value");

    let other = history(&org, "keep-other").await.join("\n");
    assert!(
        other.contains(VALUE),
        "a move only scrubs its own destination"
    );
}
