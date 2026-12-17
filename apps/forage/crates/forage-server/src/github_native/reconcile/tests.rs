use forage_grpc::DestinationType;
use serde_json::json;

use super::*;
use crate::github_native::intake;
use crate::github_native::wire;

const OLD: &str = "0123456789abcdef0123456789abcdef01234567";
const TIP: &str = "1123456789abcdef0123456789abcdef01234567";

fn destination() -> forage_grpc::Destination {
    forage_grpc::Destination {
        name: "testing".into(), environment: "staging".into(), organisation: "sample-tenant".into(),
        r#type: Some(DestinationType { organisation: "forest".into(), name: "terraform".into(), version: 1, ..Default::default() }),
        metadata: [
            ("forest_github_source".into(), json!({"project":"sample-project","repository":"sample-owner/infra-source",
                "repository_id":87,"installation_id":47,"branch":"releases/current"}).to_string()),
        ].into(),
        ..Default::default()
    }
}

fn push() -> Observation {
    let body = json!({"installation":{"id":47},"repository":{"id":87,"full_name":"sample-owner/infra-source","owner":{"id":66}},
        "ref":"refs/heads/releases/current","after":TIP,"deleted":false,"forced":false});
    intake::verified("push", &serde_json::to_vec(&body).unwrap()).unwrap().unwrap()
}

fn annotated(route: &Route<'_>, sha: &str, pull: Option<u64>) -> Artifact {
    let request = wire::annotation(route, "artifact".into(), CommitSha::parse(sha).unwrap(), pull, &Default::default());
    Artifact {
        r#ref: request.r#ref,
        metadata: request.metadata,
        source: request.source,
        project: request.project,
        ..Default::default()
    }
}

#[test]
fn a_tip_is_behind_only_when_its_route_has_an_older_push_release() {
    let d = destination();
    let observed = push();
    let route = Route::from_destination(&d, &d.organisation, &observed).unwrap();
    let tip = CommitSha::parse(TIP).unwrap();

    assert_eq!(release_state(&[], &route, tip), Release::Never);
    assert_eq!(release_state(&[annotated(&route, OLD, None)], &route, tip), Release::Behind);
    assert_eq!(
        release_state(&[annotated(&route, TIP, None), annotated(&route, OLD, None)], &route, tip),
        Release::Current
    );
    assert_eq!(release_state(&[annotated(&route, OLD, Some(712))], &route, tip), Release::Never);
}

#[test]
fn an_unreleased_tip_fires_once_after_the_grace_period_and_again_for_a_new_tip() {
    let start = Instant::now();
    let tip = CommitSha::parse(TIP).unwrap();
    let mut unreleased = Unreleased { tip, since: start, fired: false };

    assert!(!due(&mut unreleased, tip, start + GRACE / 2));
    assert!(due(&mut unreleased, tip, start + GRACE));
    assert!(!due(&mut unreleased, tip, start + GRACE * 2));

    let next = CommitSha::parse(OLD).unwrap();
    assert!(!due(&mut unreleased, next, start + GRACE * 2));
    assert!(due(&mut unreleased, next, start + GRACE * 3));
}
