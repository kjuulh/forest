use forage_grpc::{Artifact, DestinationType};
use serde_json::{Value, json};

use super::*;
use crate::providers::github_annotations::pr_inputs::native::{Account, CommitDetails, PrDetails};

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

fn verified(event: &str, body: &Value) -> Result<Option<Observation>, ()> {
    intake::verified(event, &serde_json::to_vec(body).unwrap())
}

fn destination() -> Destination {
    Destination {
        name: "testing".into(), environment: "staging".into(), organisation: "sample-tenant".into(),
        r#type: Some(DestinationType { organisation: "forest".into(), name: "terraform".into(), version: 1, ..Default::default() }),
        metadata: [
            ("forest_github_source".into(), json!({"project":"different-forest-project","repository":"sample-owner/infra-source",
                "repository_id":87,"installation_id":47,"branch":"releases/current","includes":["asset.zip"],"exclude":"unused"}).to_string()),
        ].into(),
        ..Default::default()
    }
}

#[test]
fn a_push_can_submit_only_its_signed_sha_while_it_is_the_protected_tip() {
    let observation = verified("push", &push()).unwrap().unwrap();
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
    let observation = verified("pull_request", &pull()).unwrap().unwrap();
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
    let observed = verified("push", &push()).unwrap().unwrap();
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
        let other = verified("push", &body).unwrap().unwrap();
        assert!(Route::from_destination(&d, &d.organisation, &other).is_none());
    }
    let mut unconfigured = d.clone();
    unconfigured.metadata.remove("forest_github_source");
    assert!(Route::from_destination(&unconfigured, &d.organisation, &observed).is_none());
}

#[test]
fn an_omitted_installation_uses_the_bound_delivery_and_an_explicit_mismatch_does_not() {
    let observation = verified("push", &push()).unwrap().unwrap();
    let mut d = destination();
    let configured = d.metadata.get_mut("forest_github_source").unwrap();
    let mut source: Value = serde_json::from_str(configured).unwrap();
    source.as_object_mut().unwrap().remove("installation_id");
    *configured = source.to_string();
    let route = Route::from_destination(&d, &d.organisation, &observation).unwrap();
    assert_eq!(route.repository.installation_id(), 47);

    source["installation_id"] = json!(48);
    d.metadata
        .insert("forest_github_source".into(), source.to_string());
    assert!(Route::from_destination(&d, &d.organisation, &observation).is_none());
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
    let observation = verified("push", &push()).unwrap().unwrap();
    let route = Route::from_destination(&d, &d.organisation, &observation).unwrap();
    wire::annotation(
        &route,
        "artifact".into(),
        CommitSha::parse(HEAD).unwrap(),
        None,
        details,
    )
}

const REPO: &str = "https://github.com/sample-owner/infra-source";

#[test]
fn one_project_packages_all_its_matching_destinations_with_normal_selectors() {
    let d = destination();
    let mut second = d.clone();
    second.name = "reporting".into();
    second.environment = "shared".into();
    let mut other_project = d.clone();
    let source = other_project
        .metadata
        .get_mut("forest_github_source")
        .unwrap();
    *source = source.replace("different-forest-project", "another-project");
    let destinations = [d, second, other_project];
    let observation = verified("pull_request", &pull()).unwrap().unwrap();
    let projects = project_routes(&destinations, "sample-tenant", &observation);
    assert_eq!(projects.len(), 2);
    assert_eq!(projects["another-project"].len(), 1);
    let source = wire::encode_source(vec![
        ("asset.zip".into(), vec![0, 0xff]),
        ("images/example.png".into(), vec![0x89, 0, 0xff]),
    ])
    .unwrap();
    let files: Vec<_> = projects["different-forest-project"]
        .iter()
        .flat_map(|route| wire::package_for(route, source.iter().cloned()))
        .collect();
    let configs: Vec<_> = files
        .iter()
        .filter(|file| file.file_name.ends_with("/forest/config.json"))
        .map(|file| {
            (
                file.env.as_str(),
                file.destination.as_str(),
                file.file_name.as_str(),
            )
        })
        .collect();
    assert_eq!(
        configs,
        [
            (
                "staging",
                "^testing$",
                "staging/^testing$/forest/terraform@1/forest/config.json"
            ),
            (
                "shared",
                "^reporting$",
                "shared/^reporting$/forest/terraform@1/forest/config.json"
            ),
        ]
    );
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
    assert_eq!(files[0].file_content, "forest-native-zip-v1:00ff");
}

#[test]
fn a_pull_request_annotates_the_test_merge_and_keeps_friendly_display() {
    let d = destination();
    let observation = verified("pull_request", &pull()).unwrap().unwrap();
    let route = Route::from_destination(&d, &d.organisation, &observation).unwrap();
    let details = wire::Details {
        commit: commit("feat: ledger\n\nLonger body"),
        pull_request: pull_request(),
        actor: Some("octo-pusher".into()),
        before: Some(BASE.into()),
        ..Default::default()
    };
    let sha = CommitSha::parse(MERGE).unwrap();
    let bare = wire::annotation(
        &route,
        "artifact".into(),
        sha,
        Some(712),
        &Default::default(),
    );
    let request = wire::annotation(&route, "artifact".into(), sha, Some(712), &details);
    assert_eq!(
        request.source.unwrap().source_type.as_deref(),
        Some("github_pull_request")
    );
    assert!(!request.annotation_only);
    assert!(request.metadata.keys().all(|key| {
        key == "forest_pr_number"
            || key == "forest_source_asset_codec"
            || key.starts_with("forest.")
    }));
    let reference = request.r#ref.unwrap();
    assert_eq!(reference.commit_sha, MERGE);
    assert_eq!(reference.branch.as_deref(), Some("releases/current"));
    assert_eq!(reference.repo_url.as_deref(), Some(REPO));
    assert_eq!(
        reference.commit_message.as_deref(),
        Some("feat: ledger\n\nLonger body")
    );
    assert_eq!(reference.version, None);
    assert_eq!(request.metadata["forest_pr_number"], "712");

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
    assert!(!request.metadata.contains_key("forest.commit.before"));
}

#[test]
fn a_preview_takes_the_git_identity_only_from_a_head_commit_by_the_pull_request_author() {
    let d = destination();
    let observation = verified("pull_request", &pull()).unwrap().unwrap();
    let route = Route::from_destination(&d, &d.organisation, &observation).unwrap();
    let head = CommitSha::parse(HEAD).unwrap();
    let mut details = wire::Details {
        commit: commit("pushed by somebody else"),
        pull_request: pull_request(),
        ..Default::default()
    };
    details.commit.author.account = account("another-pusher", 2002);
    let metadata = wire::annotation(&route, "artifact".into(), head, Some(712), &details).metadata;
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
        ..Default::default()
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
        Some("github_push")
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
    assert_eq!(
        request.metadata["forest.commit.before"], MERGE,
        "the server walks this push chain to find which release contains which"
    );
    assert!(!request.metadata.contains_key("forest_pr_preview"));
    assert!(
        !request.metadata.contains_key("forest_pr_number"),
        "display-only merged PR is not PR source identity"
    );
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
fn the_signed_sender_and_previous_tip_are_optional_display_fields() {
    let mut body = push();
    body["sender"] = json!({"login":"octo-pusher","id":3003});
    body["before"] = json!(BASE);
    let bytes = serde_json::to_vec(&body).unwrap();
    let observation = intake::verified("push", &bytes).unwrap().unwrap();
    assert_eq!(observation.actor.as_deref(), Some("octo-pusher"));
    assert_eq!(observation.before.as_deref(), Some(BASE));

    body["sender"]["login"] = json!("dependabot[bot]");
    let bot = verified("push", &body).unwrap().unwrap();
    assert_eq!(bot.actor.as_deref(), Some("dependabot[bot]"));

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
        let observation = verified("push", &body).unwrap().unwrap();
        assert_eq!(observation.actor, None);
    }
    for before in [json!("0".repeat(40)), json!(BASE.to_uppercase()), json!(7)] {
        body["before"] = before;
        let observation = verified("push", &body).unwrap().unwrap();
        assert_eq!(observation.before, None);
    }

    let mut body = pull();
    body["sender"] = json!({"login":"octo-author","id":1001});
    body["before"] = json!(BASE);
    let preview = verified("pull_request", &body).unwrap().unwrap();
    assert_eq!(preview.actor.as_deref(), Some("octo-author"));
    assert_eq!(preview.before, None);
}

#[test]
fn a_pr_lifecycle_event_requests_a_fresh_plan_for_the_same_head() {
    let d = destination();
    let sha = CommitSha::parse(MERGE).unwrap();
    let mut body = pull();
    for action in ["reopened", "edited", "ready_for_review"] {
        body["action"] = json!(action);
        let observation = verified("pull_request", &body).unwrap().unwrap();
        let event = observation.refresh_event.as_deref().expect(action);
        let Intent::Preview { number, ref head } = observation.intent else {
            panic!("expected a PR");
        };
        assert_eq!(head, HEAD);
        let route = Route::from_destination(&d, &d.organisation, &observation).unwrap();
        let number = Some(number.get());
        let request = wire::annotation(
            &route,
            "artifact".into(),
            sha,
            number,
            &wire::Details {
                refresh_event: Some(event.into()),
                ..Default::default()
            },
        );
        let existing = [Artifact {
            r#ref: request.r#ref,
            metadata: request.metadata,
            source: request.source,
            project: request.project,
            ..Default::default()
        }];
        assert!(wire::previous_annotation(&existing, &route, sha, number, Some(event)).is_some());
        let next_merge = CommitSha::parse(BASE).unwrap();
        assert!(
            wire::previous_annotation(&existing, &route, next_merge, number, Some(event)).is_some()
        );
        assert!(
            wire::previous_annotation(&existing, &route, sha, number, Some("another-event"))
                .is_none()
        );
        assert!(wire::previous_annotation(&existing, &route, sha, number, None).is_none());
    }
}

#[test]
fn a_retry_matches_only_the_same_project_repository_branch_sha_source_and_pr() {
    let d = destination();
    let observation = verified("pull_request", &pull()).unwrap().unwrap();
    let route = Route::from_destination(&d, &d.organisation, &observation).unwrap();
    let sha = CommitSha::parse(MERGE).unwrap();
    let request = wire::annotation(
        &route,
        "artifact".into(),
        sha,
        Some(712),
        &Default::default(),
    );
    let mut existing = Artifact {
        r#ref: request.r#ref,
        metadata: request.metadata,
        source: request.source,
        project: request.project,
        ..Default::default()
    };
    let matches = |artifact: &Artifact, sha, number| {
        wire::previous_annotation(std::slice::from_ref(artifact), &route, sha, number, None)
            .is_some()
    };
    assert!(matches(&existing, sha, Some(712)));
    let mut cli = existing.clone();
    cli.metadata.remove("forest.pr.number");
    assert!(!matches(&cli, sha, Some(712)));
    assert!(!matches(&existing, sha, Some(713)));
    assert!(!matches(&existing, sha, None));
    assert!(!matches(
        &existing,
        CommitSha::parse(HEAD).unwrap(),
        Some(712)
    ));
    for reference in [
        forage_grpc::Ref {
            repo_url: Some("https://github.com/sample-owner/foreign".into()),
            ..existing.r#ref.clone().unwrap()
        },
        forage_grpc::Ref {
            branch: Some("other".into()),
            ..existing.r#ref.clone().unwrap()
        },
    ] {
        assert!(!matches(
            &Artifact {
                r#ref: Some(reference),
                ..existing.clone()
            },
            sha,
            Some(712)
        ));
    }
    existing.project.as_mut().unwrap().project = "other-project".into();
    assert!(!matches(&existing, sha, Some(712)));
}

fn rerequested(event: &str) -> Value {
    let mut body = push();
    body["action"] = json!("rerequested");
    body[event] = json!({"head_sha":HEAD,"pull_requests":[{"number":712,
        "head":{"repo":{"id":87},"sha":HEAD},"base":{"repo":{"id":87},"ref":"releases/current"}}]});
    body
}

#[test]
fn re_running_a_forest_check_requests_a_fresh_preview_of_its_pull_request() {
    for event in ["check_run", "check_suite"] {
        let body = rerequested(event);
        let observation = verified(event, &body).unwrap().expect(event);
        let Intent::Preview { number, ref head } = observation.intent else {
            panic!("expected a PR");
        };
        assert_eq!(number.get(), 712);
        assert_eq!(head, HEAD);
        assert_eq!(observation.branch, "releases/current");
        assert!(observation.refresh_event.is_some(), "{event}");

        let mut other = body.clone();
        other["sender"] = json!({"login":"octo-author","id":1001});
        assert_ne!(
            verified(event, &other).unwrap().unwrap().refresh_event,
            observation.refresh_event,
            "each re-run plans again"
        );

        for (pointer, value) in [
            ("/action", json!("completed")),
            (&*format!("/{event}/pull_requests/0/head/repo/id"), json!(2)),
            (&*format!("/{event}/pull_requests/0/head/sha"), json!(BASE)),
            (&*format!("/{event}/pull_requests"), json!([])),
        ] {
            let mut body = body.clone();
            *body.pointer_mut(pointer).unwrap() = value;
            assert!(verified(event, &body).unwrap().is_none(), "{pointer}");
        }
    }
}
