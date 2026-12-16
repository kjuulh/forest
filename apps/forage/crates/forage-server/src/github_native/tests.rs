use forage_grpc::{Destination, DestinationType};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::*;
use crate::providers::github_annotations::pr_inputs::native::{Account, CommitDetails, PrDetails};

const DELIVERY: &str = "d5735667-5e85-491c-b0ba-da3a5012d180";
const REDELIVERY: &str = "769fac90-ac62-467d-932d-be90aa1aa25b";
const HEAD: &str = "0123456789abcdef0123456789abcdef01234567";
const BASE: &str = "1123456789abcdef0123456789abcdef01234567";
const MERGE: &str = "2123456789abcdef0123456789abcdef01234567";

fn push() -> Value {
    json!({"installation":{"id":47},"repository":{"id":87,"full_name":"sample-owner/infra-source","owner":{"id":66}},
        "ref":"refs/heads/releases/current","after":HEAD,"deleted":false,"forced":false})
}

fn pull() -> Value {
    let mut body = push();
    body["action"] = json!("synchronize");
    body["number"] = json!(712);
    body["pull_request"] = json!({"number":712,"state":"open","merge_commit_sha":BASE,
        "head":{"repo":{"id":87},"sha":HEAD},"base":{"repo":{"id":87},"ref":"releases/current"}});
    body
}

fn verified(event: &str, body: &Value) -> Result<Option<(String, Observation)>, ()> {
    intake::verified(event, DELIVERY, &serde_json::to_vec(body).unwrap())
}

fn destination() -> Destination {
    Destination {
        name: "testing".into(), environment: "staging".into(), organisation: "sample-tenant".into(),
        r#type: Some(DestinationType { organisation: "forest".into(), name: "terraform".into(), version: 1, ..Default::default() }),
        metadata: [
            ("forest_github_source".into(), json!({"project":"different-forest-project","repository":"sample-owner/infra-source",
                "repository_id":87,"installation_id":47,"branch":"releases/current","includes":["asset.zip"],"exclude":"unused"}).to_string()),
            ("forest_release_project_id".into(), "72805b3c-bb64-44da-a897-d3e1ef2eef98".into()),
        ].into(),
        ..Default::default()
    }
}

#[test]
fn a_push_can_submit_only_its_signed_sha_while_it_is_the_protected_tip() {
    let (_, observation) = verified("push", &push()).unwrap().unwrap();
    let Intent::Push { sha } = observation.intent else {
        panic!("expected a push")
    };
    let signed = CommitSha::parse(&sha).unwrap();
    assert_eq!(
        current_push_revision(signed, CommitSha::parse(HEAD).unwrap()),
        Some(signed)
    );
    assert_eq!(
        current_push_revision(signed, CommitSha::parse(BASE).unwrap()),
        None
    );
    for (field, value) in [
        ("ref", json!("refs/tags/releases/current")),
        ("forced", json!(true)),
        ("deleted", json!(true)),
    ] {
        let mut body = push();
        body[field] = value;
        assert!(verified("push", &body).unwrap().is_none());
    }
    let mut body = push();
    body["after"] = json!("0".repeat(40));
    assert!(verified("push", &body).is_err());
}

#[test]
fn the_preview_requires_an_open_same_repository_pr_and_ignores_the_hinted_merge() {
    let (_, observation) = verified("pull_request", &pull()).unwrap().unwrap();
    let Intent::Preview { number, head } = observation.intent else {
        panic!("expected a PR")
    };
    assert_eq!(number.get(), 712);
    assert_eq!(head, HEAD);
    for (field, value) in [
        ("/pull_request/head/repo/id", json!(2)),
        ("/pull_request/base/repo/id", json!(2)),
        ("/pull_request/state", json!("closed")),
        ("/action", json!("closed")),
    ] {
        let mut body = pull();
        *body.pointer_mut(field).unwrap() = value;
        assert!(verified("pull_request", &body).unwrap().is_none());
    }
    let mut body = pull();
    body["pull_request"]["number"] = json!(713);
    assert!(verified("pull_request", &body).is_err());
}

#[test]
fn a_destination_cannot_receive_another_tenants_or_installations_delivery() {
    let d = destination();
    let (_, observed) = verified("push", &push()).unwrap().unwrap();
    let route = Route::from_destination(&d, &d.organisation, &observed).unwrap();
    assert_eq!(route.project().project, "different-forest-project");
    assert_eq!(
        route.repository_url(),
        "https://github.com/sample-owner/infra-source"
    );
    assert!(Route::from_destination(&d, "second-tenant", &observed).is_none());
    for (field, value) in [
        ("/installation/id", json!(48)),
        ("/repository/id", json!(88)),
        ("/repository/full_name", json!("sample-owner/other")),
        ("/ref", json!("refs/heads/releases/old")),
    ] {
        let mut body = push();
        *body.pointer_mut(field).unwrap() = value;
        let (_, other) = verified("push", &body).unwrap().unwrap();
        assert!(Route::from_destination(&d, &d.organisation, &other).is_none());
    }
    let mut changed = d.clone();
    changed
        .metadata
        .get_mut("forest_github_source")
        .unwrap()
        .push(' ');
    let changed = Route::from_destination(&changed, &d.organisation, &observed).unwrap();
    assert_ne!(route.fingerprint, changed.fingerprint);
    assert_ne!(route.source_sha256, changed.source_sha256);
    let mut unconfigured = d.clone();
    unconfigured.metadata.remove("forest_github_source");
    assert!(Route::from_destination(&unconfigured, &d.organisation, &observed).is_none());
}

fn account(login: &str, id: u64) -> Option<Account> {
    Some(Account {
        login: login.into(),
        id,
    })
}

fn commit(message: &str) -> CommitDetails {
    let mut commit = CommitDetails {
        message: message.into(),
        first_parent: Some(CommitSha::parse(BASE).unwrap()),
        ..Default::default()
    };
    commit.author.name = Some("Octo Author".into());
    commit.author.email = Some("author@example.com".into());
    commit.author.account = account("octo-author", 1001);
    commit.committer.name = Some("GitHub".into());
    commit.committer.email = Some("noreply@github.com".into());
    commit.committer.account = account("web-flow", 19864447);
    commit
}

fn pull_request() -> Option<PrDetails> {
    Some(PrDetails {
        number: 712,
        title: Some("Move the ledger".into()),
        author: account("octo-author", 1001),
        branch: Some("feature/ledger".into()),
    })
}

fn annotate_push(details: &wire::Details) -> forage_grpc::AnnotateReleaseRequest {
    let d = destination();
    let (_, observation) = verified("push", &push()).unwrap().unwrap();
    let route = Route::from_destination(&d, &d.organisation, &observation).unwrap();
    wire::annotation(
        &route,
        "artifact".into(),
        Default::default(),
        CommitSha::parse(HEAD).unwrap(),
        None,
        details,
    )
}

const REPO: &str = "https://github.com/sample-owner/infra-source";

#[test]
fn annotation_pins_the_verified_merge_and_raw_destination_config() {
    use crate::providers::github_annotations::pr_inputs::native::NativeRevision;
    let d = destination();
    let (_, observation) = verified("pull_request", &pull()).unwrap().unwrap();
    let route = Route::from_destination(&d, &d.organisation, &observation).unwrap();
    let revision = NativeRevision {
        base: CommitSha::parse(BASE).unwrap(),
        head: CommitSha::parse(HEAD).unwrap(),
        candidate: CommitSha::parse(MERGE).unwrap(),
    };
    let target = PrTarget::new(route.repository.clone(), 712, HEAD.into(), 1).unwrap();
    let (files, pins) = wire::encode_package(
        &route,
        vec![
            ("asset.zip".into(), vec![0, 0xff]),
            ("images/example.png".into(), vec![0x89, 0, 0xff]),
        ],
    )
    .unwrap();
    let image = files
        .iter()
        .find(|f| f.file_name.ends_with("/images/example.png"))
        .unwrap();
    assert_eq!(
        forest_manifest::native_asset::source_bytes("images/example.png", &image.file_content)
            .unwrap()
            .as_ref(),
        [0x89, 0, 0xff]
    );
    assert_eq!(
        pins["images/example.png"],
        format!("{:x}", Sha256::digest([0x89, 0, 0xff]))
    );
    let file = &files[0];
    assert_eq!(
        file.file_name,
        "staging/^testing$/forest/terraform@1/asset.zip"
    );
    assert_eq!(file.file_content, "forest-native-zip-v1:00ff");
    let details = wire::Details {
        commit: commit("feat: ledger\n\nLonger body"),
        pull_request: pull_request(),
        actor: Some("octo-pusher".into()),
        before: Some(BASE.into()),
    };
    let preview = (target, revision);
    let bare = wire::annotation(
        &route,
        "artifact".into(),
        pins.clone(),
        revision.candidate,
        Some(&preview),
        &Default::default(),
    );
    let request = wire::annotation(
        &route,
        "artifact".into(),
        pins,
        revision.candidate,
        Some(&preview),
        &details,
    );
    for (key, value) in &bare.metadata {
        assert_eq!(request.metadata.get(key), Some(value), "{key}");
    }
    assert!(bare.metadata.keys().all(|key| key.starts_with("forest_")));
    assert!(
        request
            .metadata
            .keys()
            .all(|key| bare.metadata.contains_key(key) || key.starts_with("forest."))
    );
    assert_eq!(request.source, bare.source);
    assert_eq!(request.project, bare.project);
    let reference = request.r#ref.unwrap();
    assert_eq!(reference.commit_sha, MERGE);
    assert_eq!(reference.branch.as_deref(), Some("releases/current"));
    assert_eq!(reference.repo_url.as_deref(), Some(REPO));
    assert_eq!(
        reference.commit_message.as_deref(),
        Some("feat: ledger\n\nLonger body")
    );
    assert_eq!(reference.version, None);
    assert_eq!(request.metadata["forest_pr_preview"], "native");
    assert_eq!(request.metadata["forest_native_repository_id"], "87");
    assert_eq!(request.metadata["forest_pr_number"], "712");
    assert_eq!(
        request.metadata["forest_github_source_sha256"],
        format!("{:x}", Sha256::digest(&d.metadata["forest_github_source"]))
    );
    assert_eq!(
        serde_json::from_str::<Value>(&request.metadata["forest_native_files"]).unwrap()["asset.zip"],
        format!("{:x}", Sha256::digest([0, 0xff]))
    );

    let context = request.context.unwrap();
    assert_eq!(context.title, "Move the ledger (#712)");
    assert_eq!(bare.context.unwrap().title, "PR #712");
    let url = format!("{REPO}/pull/712");
    assert_eq!(context.web.as_deref(), Some(url.as_str()));
    assert_eq!(context.pr.as_deref(), Some(url.as_str()));
    for (key, value) in [
        ("forest.author.origin", "github-api"),
        ("forest.author.github_login", "octo-author"),
        ("forest.author.github_user_id", "1001"),
        ("forest.author.name", "Octo Author"),
        ("forest.commit.committer_login", "web-flow"),
        ("forest.pr.number", "712"),
        ("forest.pr.title", "Move the ledger"),
        ("forest.pr.author", "octo-author"),
        ("forest.pr.url", url.as_str()),
        ("forest.pr.branch", "feature/ledger"),
        ("forest.actor.login", "octo-pusher"),
    ] {
        assert_eq!(request.metadata[key], value, "{key}");
    }
    assert_eq!(
        request.metadata["forest.commit.compare_url"],
        format!("{url}/files")
    );
}

#[test]
fn a_preview_takes_the_git_identity_only_from_a_head_commit_by_the_pull_request_author() {
    let d = destination();
    let (_, observation) = verified("pull_request", &pull()).unwrap().unwrap();
    let route = Route::from_destination(&d, &d.organisation, &observation).unwrap();
    let head = CommitSha::parse(HEAD).unwrap();
    let revision = crate::providers::github_annotations::pr_inputs::native::NativeRevision {
        base: head,
        head,
        candidate: head,
    };
    let preview = (
        PrTarget::new(route.repository.clone(), 712, HEAD.into(), 1).unwrap(),
        revision,
    );
    let mut details = wire::Details {
        commit: commit("pushed by somebody else"),
        pull_request: pull_request(),
        ..Default::default()
    };
    details.commit.author.account = account("another-pusher", 2002);
    let metadata = wire::annotation(
        &route,
        "artifact".into(),
        Default::default(),
        head,
        Some(&preview),
        &details,
    )
    .metadata;
    assert_eq!(metadata["forest.author.github_login"], "octo-author");
    assert_eq!(metadata["forest.author.github_user_id"], "1001");
    assert!(!metadata.contains_key("forest.author.name"));
    assert!(!metadata.contains_key("forest.author.email"));
    assert_eq!(metadata["forest.commit.author_login"], "another-pusher");
}

#[test]
fn a_push_records_the_commit_its_author_and_the_pull_request_it_merged() {
    let request = annotate_push(&wire::Details {
        commit: commit("feat: ledger (#712)\n\nLonger body\n"),
        pull_request: pull_request(),
        actor: Some("octo-pusher".into()),
        before: Some(MERGE.into()),
    });
    let context = request.context.unwrap();
    assert_eq!(context.title, "feat: ledger (#712)");
    assert_eq!(context.web.unwrap(), format!("{REPO}/commit/{HEAD}"));
    assert_eq!(context.pr.unwrap(), format!("{REPO}/pull/712"));
    let reference = request.r#ref.unwrap();
    assert_eq!(reference.commit_sha, HEAD);
    assert_eq!(
        reference.commit_message.as_deref(),
        Some("feat: ledger (#712)\n\nLonger body")
    );
    assert_eq!(
        reference.version.as_deref(),
        Some("releases/current-0123456")
    );
    assert_eq!(
        request.source.unwrap().source_type.as_deref(),
        Some("github_native_push")
    );
    for (key, value) in [
        ("forest.author.origin", "github-api"),
        ("forest.author.github_login", "octo-author"),
        ("forest.author.github_user_id", "1001"),
        ("forest.author.name", "Octo Author"),
        ("forest.commit.author_name", "Octo Author"),
        ("forest.commit.author_email", "author@example.com"),
        ("forest.commit.author_login", "octo-author"),
        ("forest.commit.committer_name", "GitHub"),
        ("forest.commit.committer_email", "noreply@github.com"),
        ("forest.commit.committer_login", "web-flow"),
        ("forest.pr.number", "712"),
        ("forest.pr.branch", "feature/ledger"),
        ("forest.actor.login", "octo-pusher"),
    ] {
        assert_eq!(request.metadata[key], value, "{key}");
    }
    assert_eq!(
        request.metadata["forest.commit.compare_url"],
        format!("{REPO}/compare/{MERGE}...{HEAD}")
    );
    assert!(!request.metadata.contains_key("forest_pr_preview"));
}

#[test]
fn a_commit_email_never_names_the_release_author() {
    let mut details = wire::Details {
        commit: commit("feat: ledger"),
        ..Default::default()
    };
    assert!(
        !annotate_push(&details)
            .metadata
            .contains_key("forest.author.email")
    );
    details.commit.author.account = None;
    let metadata = annotate_push(&details).metadata;
    assert_eq!(metadata["forest.author.name"], "Octo Author");
    assert!(!metadata.contains_key("forest.author.email"));
    assert!(!metadata.contains_key("forest.author.github_user_id"));
    assert_eq!(metadata["forest.commit.author_email"], "author@example.com");
}

#[test]
fn a_push_without_a_pull_request_or_known_author_omits_what_it_does_not_know() {
    let request = annotate_push(&wire::Details {
        commit: CommitDetails {
            first_parent: Some(CommitSha::parse(BASE).unwrap()),
            ..Default::default()
        },
        before: Some("not-a-sha".into()),
        ..Default::default()
    });
    let context = request.context.unwrap();
    assert_eq!(context.title, "Push to releases/current");
    assert_eq!(context.pr, None);
    assert_eq!(request.r#ref.unwrap().commit_message, None);
    let display: Vec<_> = request
        .metadata
        .iter()
        .filter(|(key, _)| key.starts_with("forest."))
        .collect();
    assert_eq!(
        display,
        [(
            &"forest.commit.compare_url".to_string(),
            &format!("{REPO}/compare/{BASE}...{HEAD}")
        )]
    );
    let orphan = annotate_push(&Default::default());
    assert!(!orphan.metadata.keys().any(|key| key.starts_with("forest.")));
}

#[test]
fn display_text_loses_control_characters_and_is_bounded_on_character_boundaries() {
    let mut details = wire::Details {
        commit: commit(&format!(
            "  \u{1b}[31msubject\twith\rcontrols\u{0}\n\n{}",
            "é".repeat(8 * 1024)
        )),
        pull_request: pull_request(),
        actor: Some("octo\npusher".into()),
        ..Default::default()
    };
    details.commit.author.name = Some(format!("Na\u{7}me\n{}", "ø".repeat(400)));
    details.commit.author.email = Some(" \t\n ".into());
    let pr = details.pull_request.as_mut().unwrap();
    pr.title = Some(format!("Ti\ntle{}", "å".repeat(400)));
    pr.branch = Some("feature/\u{0}ledger".into());
    let request = annotate_push(&details);

    let message = request.r#ref.unwrap().commit_message.unwrap();
    assert!(message.starts_with("[31msubjectwithcontrols\n\né"));
    assert!(message.len() <= 8 * 1024 && message.len() > 8 * 1024 - 2);
    assert!(message.chars().all(|c| c == '\n' || !c.is_control()));
    assert_eq!(request.context.unwrap().title, "[31msubjectwithcontrols");

    let name = &request.metadata["forest.commit.author_name"];
    assert!(name.starts_with("Nameø") && name.chars().count() == 256);
    assert_eq!(request.metadata["forest.author.name"], *name);
    assert!(!request.metadata.contains_key("forest.commit.author_email"));
    assert!(!request.metadata.contains_key("forest.author.email"));
    let title = &request.metadata["forest.pr.title"];
    assert!(title.starts_with("Titleå") && title.chars().count() == 200);
    assert_eq!(request.metadata["forest.pr.branch"], "feature/ledger");
    assert_eq!(request.metadata["forest.actor.login"], "octopusher");
}

#[test]
fn a_receipt_stored_before_the_display_fields_still_deserializes() {
    let stored = json!({
        "type":"received",
        "observation":{"installation":47,"repository":87,"owner":66,"name":"sample-owner/infra-source",
            "branch":"releases/current","intent":{"lane":"push","sha":HEAD}},
        "organisation":"test-tenant","integration":"test-binding","routes":["fingerprint"]
    });
    let Event::Received { observation, .. } = serde_json::from_value(stored.clone()).unwrap();
    assert_eq!(observation.actor, None);
    assert_eq!(observation.before, None);
    assert_eq!(observation.intent, Intent::Push { sha: HEAD.into() });
    let (_, unsigned) = verified("push", &push()).unwrap().unwrap();
    assert_eq!(
        serde_json::to_value(&unsigned).unwrap(),
        stored["observation"]
    );
}

#[test]
fn the_signed_sender_and_previous_tip_are_optional_and_never_change_the_receipt() {
    let mut body = push();
    body["sender"] = json!({"login":"octo-pusher","id":3003});
    body["before"] = json!(BASE);
    let bytes = serde_json::to_vec(&body).unwrap();
    let (id, observation) = intake::verified("push", DELIVERY, &bytes).unwrap().unwrap();
    assert_eq!(id, format!("47/{:x}", Sha256::digest(&bytes)));
    assert_eq!(
        observation.actor,
        Some(intake::Actor {
            login: "octo-pusher".into(),
            id: 3003
        })
    );
    assert_eq!(observation.before.as_deref(), Some(BASE));
    let stored = serde_json::to_value(&observation).unwrap();
    let restored: Observation = serde_json::from_value(stored).unwrap();
    assert_eq!(restored.actor, observation.actor);
    assert_eq!(restored.before, observation.before);

    body["sender"]["login"] = json!("dependabot[bot]");
    let (_, bot) = verified("push", &body).unwrap().unwrap();
    assert_eq!(bot.actor.unwrap().login, "dependabot[bot]");

    for sender in [
        json!({"login":"has space","id":3003}),
        json!({"login":"<script>","id":3003}),
        json!({"login":"a".repeat(40),"id":3003}),
        json!({"login":"","id":3003}),
        json!({"login":"octo-pusher","id":0}),
        json!({"login":"octo-pusher"}),
        json!("octo-pusher"),
    ] {
        body["sender"] = sender;
        let (_, observation) = verified("push", &body).unwrap().unwrap();
        assert_eq!(observation.actor, None);
    }
    for before in [json!("0".repeat(40)), json!(BASE.to_uppercase()), json!(7)] {
        body["before"] = before;
        let (_, observation) = verified("push", &body).unwrap().unwrap();
        assert_eq!(observation.before, None);
    }

    let mut body = pull();
    body["sender"] = json!({"login":"octo-author","id":1001});
    body["before"] = json!(BASE);
    let (_, preview) = verified("pull_request", &body).unwrap().unwrap();
    assert_eq!(preview.actor.unwrap().login, "octo-author");
    assert_eq!(preview.before, None);
}

#[test]
fn changing_the_unverified_delivery_header_cannot_bypass_replay_identity() {
    let body = serde_json::to_vec(&push()).unwrap();
    let (first, _) = intake::verified("push", DELIVERY, &body).unwrap().unwrap();
    let (second, _) = intake::verified("push", REDELIVERY, &body)
        .unwrap()
        .unwrap();
    assert_eq!(first, second);
    let mut newer = push();
    newer["after"] = json!(BASE);
    assert_ne!(first, verified("push", &newer).unwrap().unwrap().0);
}

#[tokio::test]
async fn replay_keeps_one_durable_receipt_across_concurrent_writers() {
    let Ok(url) = std::env::var("FORAGE_TEST_DATABASE_URL") else {
        return;
    };
    let pool = sqlx::PgPool::connect(&url).await.unwrap();
    let events = forage_db::event_store(&pool).await.unwrap();
    let (_, observation) = verified("push", &push()).unwrap().unwrap();
    let id = Uuid::new_v4().to_string();
    let event = Event::Received {
        observation,
        organisation: "test-tenant".into(),
        integration: "test-binding".into(),
        routes: vec![],
    };
    let (a, b) = tokio::join!(
        record(&events, &id, event.clone()),
        record(&events, &id, event.clone())
    );
    a.unwrap();
    b.unwrap();
    record(&events, &id, event).await.unwrap();
    assert_eq!(
        events.load::<Receipt>(&id).await.unwrap().unwrap().version,
        1
    );
}
