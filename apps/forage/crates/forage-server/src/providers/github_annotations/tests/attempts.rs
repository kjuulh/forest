use forage_core::integrations::github_pr::{
    MergeState, PlanView, PreviewPlan, PreviewState, Scope, StageActivity, StageProgress,
};

use super::*;

fn projection<'a>(target: &'a PrTarget, merged: Option<MergeState>) -> RenderedAnnotation<'a> {
    let project = ProjectRef {
        organisation: ForestId::new("org").unwrap(),
        project: ForestId::new("project").unwrap(),
    };
    let scope = Scope {
        project,
        environment: Label::new("test").unwrap(),
        destination: Label::new("test").unwrap(),
        root: None,
    };
    let preview = [PreviewPlan {
        scope,
        release: ForestId::new("preview").unwrap(),
        plan: PlanView::Unavailable,
        diff: None,
    }];
    let stages = [StageProgress {
        scope,
        release: ForestId::new("deployment").unwrap(),
        stage: ForestId::new("deploy").unwrap(),
        intent: Label::new("release").unwrap(),
        approval: None,
        activity: StageActivity::Pending,
    }];
    let rollout = match merged {
        None => Rollout::Open {
            state: PreviewState::Unavailable,
            plans: &preview,
        },
        Some(state) => Rollout::Merged {
            step: forage_core::integrations::github_pr::PipelineStep::Deploy,
            plans: &[],
            preview: Some(preview[0]),
            merge_sha: CommitSha::parse(&"b".repeat(40)).unwrap(),
            state,
            stages: &stages,
        },
    };
    render(
        target,
        &AnnotationView::Trusted {
            origin: &ForestOrigin::new("https://forest.example").unwrap(),
            project,
            route: None,
            rollout,
        },
    )
    .unwrap()
}

fn completed(id: u64, external: &str, view: &RenderedAnnotation<'_>, conclusion: &str) -> Value {
    let mut value = with_output(check(id, APP_ID, SHA, external, Some(conclusion)), view);
    value["details_url"] = json!(view.details_url().unwrap());
    value
}

fn patch(
    id: u64,
    view: &RenderedAnnotation<'_>,
    conclusion: &str,
    release: &str,
    response: &Value,
) -> Step {
    Step::json(Method::PATCH, format!("{CHECKS}/{id}"), StatusCode::OK, response.clone()).payload(json!({
        "status":"completed", "conclusion": conclusion,
        "details_url":format!("https://forest.example/orgs/org/projects/project/releases/{release}"),
        "output":{"title":view.check_title(),"summary":view.check_summary()}
    }))
}

#[tokio::test]
async fn merge_before_preview_completion_is_neutral_until_the_same_id_reports_success() {
    let target = target();
    let base = target.external_id();
    let progress = projection(&target, Some(MergeState::Applying));
    let deployed = projection(&target, Some(MergeState::Succeeded));
    let interim = completed(55, &base, &progress, "neutral");
    let final_check = completed(55, &base, &deployed, "success");
    for pending in [false, true] {
        let fake = FakeGitHub::start(|_| {
            let mut steps = vec![mint("checks")];
            if pending {
                steps.push(list_checks(json!([check(55, APP_ID, SHA, &base, None)])));
                steps.push(patch(55, &progress, "neutral", "deployment", &interim));
            } else {
                steps.push(list_checks(json!([])));
                steps.push(Step::json(Method::POST, CHECKS, StatusCode::CREATED, interim.clone()).payload(json!({
                    "name":"Forest / PR #42 rollout", "external_id":base,"head_sha":SHA,
                    "status":"completed","conclusion":"neutral","details_url":"https://forest.example/orgs/org/projects/project/releases/deployment",
                    "output":{"title":progress.check_title(),"summary":progress.check_summary()}
                })));
            }
            steps.extend([mint("checks"), list_checks(json!([interim])),
                patch(55, &deployed, "success", "deployment", &final_check)]);
            steps
        }).await;
        for view in [&progress, &deployed] {
            assert_eq!(
                fake.app.upsert_pr_check(&target, view).await.unwrap().get(),
                55
            );
        }
        fake.finished();
    }
}

#[tokio::test]
async fn preview_finishes_and_the_latest_attempt_tracks_merge_without_reopening_or_unsealing() {
    let target = target();
    let base = target.external_id();
    let next = format!("{base}/attempt/1");
    let preview = projection(&target, None);
    let deploying = projection(&target, Some(MergeState::Applying));
    let failed = projection(&target, Some(MergeState::Failed));
    let original = completed(55, &base, &preview, "neutral");
    let retry = completed(63, &next, &preview, "neutral");
    let progress = completed(63, &next, &deploying, "neutral");
    let sealed = completed(63, &next, &failed, "failure");
    let fake = FakeGitHub::start(|_| vec![
        mint("checks"),list_checks(json!([check(55, APP_ID, SHA, &base, None)])),
        patch(55, &preview, "neutral", "preview", &original),
        mint("checks"),list_checks(json!([original])),
        Step::json(Method::POST, CHECKS, StatusCode::CREATED, retry.clone()).payload(json!({
            "name":"Forest / PR #42 rollout", "external_id":next,"head_sha":SHA,
            "status":"completed","conclusion":"neutral", "details_url":"https://forest.example/orgs/org/projects/project/releases/preview",
            "output":{"title":preview.check_title(),"summary":preview.check_summary()}
        })),
        mint("checks"),list_checks(json!([retry,original])),
        mint("checks"),list_checks(json!([original,check(71,APP_ID+1,SHA,&format!("{base}/attempt/2"),None),retry])),
        patch(63,&deploying,"neutral","deployment",&progress),
        mint("checks"),list_checks(json!([progress,original])),
        patch(63,&failed,"failure","deployment",&sealed),
        mint("checks"),list_checks(json!([original,sealed])),
    ]).await;
    assert_eq!(
        fake.app
            .upsert_pr_check(&target, &preview)
            .await
            .unwrap()
            .get(),
        55
    );
    for _ in 0..2 {
        assert_eq!(
            fake.app
                .upsert_guarded_pr_check(&target, &preview, NonZeroU64::new(55), async || Ok(true))
                .await
                .unwrap()
                .get(),
            63
        );
    }
    for view in [&deploying, &failed] {
        assert_eq!(
            fake.app.upsert_pr_check(&target, view).await.unwrap().get(),
            63
        );
    }
    assert_eq!(
        fake.app.upsert_pr_check(&target, &deploying).await,
        Err(GitHubAnnotationError::CompletedCheck)
    );
    fake.finished();
}
