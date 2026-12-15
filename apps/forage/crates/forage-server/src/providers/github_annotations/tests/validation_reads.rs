use forage_core::integrations::github_pr::ValidationStatus;

use super::*;
use crate::providers::github_annotations::validation::{
    ValidationRead, ValidationSpec, ValidationUnavailable,
};

const OTHER_SHA: &str = "0000000000000000000000000000000000000000";
const PULL: &str = "/repos/acme/demo/pulls/42";

fn pull() -> Value {
    json!({
        "number": 42,
        "state": "open",
        "base": {"repo": {"id": 93}},
        "head": {"repo": {"id": 93}, "sha": SHA},
        "url": "https://untrusted.invalid/never-sent"
    })
}

fn pull_read(pr: Value) -> [Step; 2] {
    [
        mint_scoped("pull_requests", "read"),
        Step::json(Method::GET, PULL, StatusCode::OK, pr).bearer(PR_READ_TOKEN),
    ]
}

fn run(id: u64, conclusion: &str) -> Value {
    json!({
        "id": id,
        "app": {"id": 15368},
        "name": "Format and validate",
        "head_sha": SHA,
        "pull_requests": [{
            "number": 42,
            "base": {"repo": {"id": 93}},
            "head": {"repo": {"id": 93}}
        }],
        "status": "completed",
        "conclusion": conclusion,
        "output": {"summary": "never publish upstream text"},
        "details_url": "https://untrusted.invalid/never-sent"
    })
}

fn page(runs: Vec<Value>, total: usize) -> Step {
    Step::json(
        Method::GET,
        format!(
            "/repos/acme/demo/commits/{SHA}/check-runs?check_name=Format+and+validate&filter=all&per_page=25"
        ),
        StatusCode::OK,
        json!({"check_runs": runs, "total_count": total}),
    )
    .bearer(CHECKS_READ_TOKEN)
}

async fn read_page(step: Step) -> ValidationRead {
    let fake = FakeGitHub::start(|_| {
        pull_read(pull())
            .into_iter()
            .chain([mint_scoped("checks", "read"), step])
            .collect()
    })
    .await;
    let result = fake
        .app
        .read_validation(&target(), ValidationSpec::default())
        .await
        .unwrap();
    fake.finished();
    result
}

#[tokio::test]
async fn current_target_comes_from_the_designated_pull_not_an_observation() {
    let mut pr = pull();
    pr["head"]["sha"] = json!(OTHER_SHA);
    let fake = FakeGitHub::start(|_| pull_read(pr).into()).await;
    let target = target();
    let current = fake
        .app
        .current_validation_target(target.repository(), NonZeroU64::new(42).unwrap())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(current.repository(), target.repository());
    assert_eq!(current.head_sha(), OTHER_SHA);
    assert_eq!(current.number(), target.number());
    fake.finished();
}

#[tokio::test]
async fn closed_forked_or_changed_pulls_never_mint_a_checks_token() {
    for (field, value, reason) in [
        ("/state", json!("closed"), ValidationUnavailable::Closed),
        (
            "/head/repo",
            json!({"id": 94}),
            ValidationUnavailable::UntrustedHead,
        ),
        (
            "/head/repo",
            Value::Null,
            ValidationUnavailable::UntrustedHead,
        ),
        ("/head/sha", json!(OTHER_SHA), ValidationUnavailable::Stale),
    ] {
        let mut pr = pull();
        *pr.pointer_mut(field).unwrap() = value;
        let fake = FakeGitHub::start(|_| pull_read(pr).into()).await;
        assert_eq!(
            fake.app
                .read_validation(&target(), ValidationSpec::default())
                .await,
            Ok(ValidationRead::Unavailable(reason))
        );
        fake.finished();
    }
}

#[tokio::test]
async fn a_different_pr_or_base_repo_is_not_authoritative() {
    for (field, value) in [("/number", json!(43)), ("/base/repo/id", json!(94))] {
        let mut pr = pull();
        *pr.pointer_mut(field).unwrap() = value;
        let fake = FakeGitHub::start(|_| pull_read(pr).into()).await;
        assert_eq!(
            fake.app
                .read_validation(&target(), ValidationSpec::default())
                .await,
            Err(GitHubAnnotationError::InvalidResponse)
        );
        fake.finished();
    }
}

#[tokio::test]
async fn only_the_designated_actions_check_can_supply_a_terminal_result() {
    let mut impostors = Vec::new();
    for (field, value) in [
        ("/app/id", json!(15369)),
        ("/name", json!("Format and Validate")),
        ("/head_sha", json!(OTHER_SHA)),
        ("/pull_requests", json!([])),
        ("/pull_requests/0/number", json!(43)),
        ("/pull_requests/0/base/repo/id", json!(94)),
        ("/pull_requests/0/head/repo/id", json!(94)),
    ] {
        let mut other = run(1 + impostors.len() as u64, "success");
        *other.pointer_mut(field).unwrap() = value;
        impostors.push(other);
    }
    assert_eq!(
        read_page(page(impostors.clone(), impostors.len())).await,
        ValidationRead::Available(ValidationStatus::Pending)
    );
    impostors.push(run(10, "failure"));
    let count = impostors.len();
    assert_eq!(
        read_page(page(impostors, count)).await,
        ValidationRead::Available(ValidationStatus::Failure)
    );
    assert_eq!(
        read_page(page(vec![run(10, "success")], 1)).await,
        ValidationRead::Available(ValidationStatus::Success)
    );
}

#[tokio::test]
async fn reruns_and_incomplete_lists_do_not_resurface_an_old_success() {
    let mut queued = run(2, "success");
    queued["status"] = json!("queued");
    for step in [
        page(vec![], 0),
        page(vec![queued.clone()], 1),
        page(vec![run(1, "success"), queued], 2),
        page(vec![run(1, "success")], 2),
        page(vec![run(1, "success")], 1)
            .header("link", "<https://untrusted.invalid/page>; rel=\"next\""),
    ] {
        assert_eq!(
            read_page(step).await,
            ValidationRead::Available(ValidationStatus::Pending)
        );
    }
}

#[tokio::test]
async fn a_trusted_pin_is_never_replaced_by_a_different_check() {
    let id = NonZeroU64::new(33).unwrap();
    let mut foreign = run(id.get(), "success");
    foreign["pull_requests"][0]["number"] = json!(43);
    for (status, data, expected) in [
        (
            StatusCode::OK,
            run(id.get(), "success"),
            Ok(ValidationRead::Available(ValidationStatus::Success)),
        ),
        (
            StatusCode::OK,
            foreign,
            Ok(ValidationRead::Available(ValidationStatus::Pending)),
        ),
        (
            StatusCode::NOT_FOUND,
            json!({}),
            Ok(ValidationRead::Available(ValidationStatus::Pending)),
        ),
        (
            StatusCode::OK,
            run(34, "success"),
            Err(GitHubAnnotationError::InvalidResponse),
        ),
    ] {
        let fake = FakeGitHub::start(|_| {
            pull_read(pull())
                .into_iter()
                .chain([
                    mint_scoped("checks", "read"),
                    Step::json(Method::GET, format!("{CHECKS}/{id}"), status, data)
                        .bearer(CHECKS_READ_TOKEN),
                ])
                .collect()
        })
        .await;
        assert_eq!(
            fake.app
                .read_validation(&target(), ValidationSpec { check_id: Some(id) })
                .await,
            expected
        );
        fake.finished();
    }
}
