use std::collections::HashMap;

use forest_grpc_interface::{
    AnnotateReleaseRequest, ArtifactContext, BeginUploadArtifactRequest, CommitArtifactRequest,
    CreateAppRequest, CreateAppTokenRequest, Project, Ref, RegisterRequest, Source,
    UploadArtifactRequest, app_service_client::AppServiceClient,
};
use forest_server::{
    destinations::{
        terraform_plans::{SavedPlan, TerraformPlanStore},
        terraformv1::saved_plans_digest,
    },
    intent_coordinator,
    services::{
        artifact_staging_registry::ArtifactStagingRegistryState, release_policy::ReleasePolicies,
    },
};
use serde_json::{Value, json};
use uuid::Uuid;

use super::fixtures::{RESTRICTED_FIXTURE_SERVICE_ACCOUNT_KEY, isolated_fixture};

fn signed<T>(body: T) -> tonic::Request<T> {
    authenticated(RESTRICTED_FIXTURE_SERVICE_ACCOUNT_KEY, body)
}

fn authenticated<T>(token: &str, body: T) -> tonic::Request<T> {
    let mut request = tonic::Request::new(body);
    request
        .metadata_mut()
        .insert("authorization", format!("Bearer {token}").parse().unwrap());
    request
}

#[sqlx::test(migrations = "./migrations")]
async fn github_annotations_follow_triggers_and_only_safe_opted_in_merges_auto_approve(
    db: sqlx::PgPool,
) -> anyhow::Result<()> {
    let fixture =
        isolated_fixture(db.clone(), Some(RESTRICTED_FIXTURE_SERVICE_ACCOUNT_KEY)).await?;
    let project = Uuid::now_v7();
    let env = Uuid::now_v7();
    let destination = Uuid::now_v7();
    sqlx::query("INSERT INTO organisations(id,name) VALUES(gen_random_uuid(),'tools')")
        .execute(&db)
        .await?;
    sqlx::query("INSERT INTO projects(id,organisation,project) VALUES($1,'tools','cloud')")
        .bind(project)
        .execute(&db)
        .await?;
    sqlx::query("INSERT INTO environments(id,organisation,name) VALUES($1,'tools','live')")
        .bind(env)
        .execute(&db)
        .await?;
    // Admission does not need to understand the runner's credentials or engine settings.
    sqlx::query("INSERT INTO destinations(id,name,organisation,environment,environment_id,type_organisation,type_name,type_version,metadata) VALUES($1,'edge','tools','live',$2,'forest','terraform',1,'{\"forest_github_source\":\"{}\"}')")
        .bind(destination).bind(env).execute(&db).await?;
    sqlx::query("INSERT INTO policies(project_id,name,policy_type,config) VALUES($1,'branches','branch_restriction',$2)")
        .bind(project).bind(json!({"target_environment":"live","branch_pattern":"^(main|release/.*)$"})).execute(&db).await?;
    sqlx::query("INSERT INTO triggers(project_id,name,branch_pattern,title_pattern,source_type_pattern,target_environments,use_pipeline) VALUES($1,'publish','.*','^Docs:', '^github_(push|pull_request)$', ARRAY['live'],true)")
        .bind(project).execute(&db).await?;
    for (name, stages) in [
        (
            "a different environment",
            json!({"other":{"type":"plan","environment":"dev"}}),
        ),
        (
            "inspect",
            json!({"review":{"type":"plan","environment":"live"}}),
        ),
        (
            "ship",
            json!({"check":{"type":"plan","environment":"live","auto_approve":true},"pause":{"type":"wait","duration_seconds":1,"depends_on":["check"]},"publish":{"type":"deploy","environment":"live","depends_on":["pause"]}}),
        ),
    ] {
        sqlx::query("INSERT INTO release_pipelines(id,project_id,name,stages) VALUES(gen_random_uuid(),$1,$2,$3)")
            .bind(project).bind(name).bind(stages).execute(&db).await?;
    }
    let registry = fixture.state.artifact_staging_registry();
    let mut client = fixture.releases();
    let mut uploader = fixture.artifacts();
    let member = fixture
        .users()
        .register(RegisterRequest {
            username: "preview-author".into(),
            email: "preview-author@example.com".into(),
            password: "TestPassword123!".into(),
        })
        .await?
        .into_inner()
        .tokens
        .unwrap()
        .access_token;
    for (revision, branch, title, proposed, start, event) in [
        (
            "a",
            "feature",
            "Docs: blocked by policy",
            false,
            false,
            None,
        ),
        ("b", "main", "Other title", false, false, None),
        ("c", "main", "Docs: comment only", true, true, None),
        (
            "c",
            "main",
            "Docs: reopened PR",
            true,
            true,
            Some(Uuid::now_v7()),
        ),
        (
            "c",
            "main",
            "Docs: edited PR",
            true,
            true,
            Some(Uuid::now_v7()),
        ),
        ("d", "release/next", "Docs: manual merge", false, true, None),
        ("f", "main", "Docs: merge", false, true, None),
        ("1", "main", "Docs: direct push", false, true, None),
        ("2", "main", "Docs: replacement merge", false, true, None),
        (
            "3",
            "main",
            "Docs: merge without policy plan summary",
            false,
            true,
            None,
        ),
        ("e", "main", "Docs: shared pipeline", true, true, None),
        ("4", "main", "Docs: competing plans", false, true, None),
        (
            "5",
            "main",
            "Docs: prepared local preview",
            true,
            true,
            None,
        ),
        ("6", "main", "Docs: prepared CI preview", true, true, None),
    ] {
        let local = revision == "5";
        if local {
            sqlx::query("UPDATE destinations SET metadata = '{}' WHERE id = $1")
                .bind(destination)
                .execute(&db)
                .await?;
        }
        let app_token;
        let token = match revision {
            "5" => member.as_str(),
            "6" => {
                let org_id: Uuid =
                    sqlx::query_scalar("SELECT id FROM organisations WHERE name = 'tools'")
                        .fetch_one(&db)
                        .await?;
                let mut apps = AppServiceClient::new(fixture.channel.clone());
                let app = apps
                    .create_app(authenticated(
                        &member,
                        CreateAppRequest {
                            organisation_id: org_id.to_string(),
                            name: "preview CI".into(),
                            description: String::new(),
                            permissions: vec![],
                        },
                    ))
                    .await?
                    .into_inner()
                    .app
                    .unwrap();
                app_token = apps
                    .create_app_token(authenticated(
                        &member,
                        CreateAppTokenRequest {
                            app_id: app.app_id,
                            name: "preview CI".into(),
                            expires_in_seconds: 3600,
                        },
                    ))
                    .await?
                    .into_inner()
                    .raw_token;
                app_token.as_str()
            }
            _ => RESTRICTED_FIXTURE_SERVICE_ACCOUNT_KEY,
        };
        if revision == "f" {
            sqlx::query("UPDATE destinations SET metadata = metadata || '{\"forest_merge_auto_approval\":\"on-merge\"}' WHERE id=$1")
                .bind(destination).execute(&db).await?;
        }
        if revision == "4" {
            sqlx::query("UPDATE release_pipelines SET stages = stages || $1 WHERE name = 'ship'")
                .bind(json!({"second-plan":{"type":"plan","environment":"live","depends_on":["pause"]}}))
                .execute(&db)
                .await?;
        }
        if revision == "e" {
            sqlx::query("UPDATE release_pipelines SET enabled=false WHERE name='inspect'")
                .execute(&db)
                .await?;
        }
        let upload_id = uploader
            .begin_upload_artifact(authenticated(token, BeginUploadArtifactRequest {}))
            .await?
            .into_inner()
            .upload_id;
        let files = [
            ("main.tf", "# comment only"),
            ("forest/config.json", r#"{"config":null,"destination":"^edge$","destination_type":"forest/terraform@1","env":"live"}"#),
        ].map(|(name, body)| UploadArtifactRequest {
            upload_id: upload_id.clone(),
            file_name: format!("live/^edge$/forest/terraform@1/{name}"),
            file_content: body.into(),
            env: "live".into(),
            destination: "^edge$".into(),
            category: "deployment".into(),
        });
        uploader
            .upload_artifact(authenticated(token, tokio_stream::iter(files)))
            .await?;
        let artifact = Uuid::parse_str(
            &uploader
                .commit_artifact(authenticated(token, CommitArtifactRequest { upload_id }))
                .await?
                .into_inner()
                .artifact_id,
        )?;
        let mut metadata = HashMap::new();
        if proposed && !local {
            metadata.insert("forest_pr_number".into(), "7".into());
        } else if matches!(revision, "d" | "f" | "2" | "3" | "4") {
            metadata.insert("forest.pr.number".into(), "7".into());
        }
        if let Some(event) = event {
            metadata.insert("forest_pr_event_fingerprint".into(), event.to_string());
        }
        let req = AnnotateReleaseRequest {
            artifact_id: artifact.to_string(),
            metadata,
            project: Some(Project {
                organisation: "tools".into(),
                project: "cloud".into(),
                ..Default::default()
            }),
            source: Some(Source {
                source_type: Some(
                    if proposed {
                        "github_pull_request"
                    } else {
                        "github_push"
                    }
                    .into(),
                ),
                ..Default::default()
            }),
            context: Some(ArtifactContext {
                title: title.into(),
                ..Default::default()
            }),
            r#ref: Some(Ref {
                commit_sha: revision.repeat(40),
                branch: Some(branch.into()),
                repo_url: Some("https://github.com/tools/cloud".into()),
                ..Default::default()
            }),
            annotation_only: false,
        };
        assert_eq!(
            client
                .annotate_release(req.clone())
                .await
                .unwrap_err()
                .code(),
            tonic::Code::Unauthenticated
        );
        if revision == "d" {
            // Recover an annotation committed before trigger evaluation.
            let mut first = req.clone();
            first.annotation_only = true;
            client.annotate_release(signed(first)).await?;
        }
        let annotation = if local {
            assert_eq!(
                client
                    .annotate_release(authenticated(token, req.clone()))
                    .await
                    .unwrap_err()
                    .code(),
                tonic::Code::PermissionDenied
            );
            sqlx::query(
                "INSERT INTO organisation_members (organisation_id, user_id, role)
                         SELECT o.id, u.id, 'member' FROM organisations o, users u
                         WHERE o.name='tools' AND u.username='preview-author'",
            )
            .execute(&db)
            .await?;
            let mut push = req.clone();
            push.source.as_mut().unwrap().source_type = Some("github_push".into());
            assert_eq!(
                client
                    .annotate_release(authenticated(token, push))
                    .await
                    .unwrap_err()
                    .code(),
                tonic::Code::PermissionDenied
            );
            let annotation = client
                .annotate_release(authenticated(token, req.clone()))
                .await?
                .into_inner()
                .artifact
                .unwrap();
            assert!(!annotation.metadata.contains_key("forest_pr_number"));
            annotation
        } else if revision == "6" {
            let mut push = req.clone();
            push.source.as_mut().unwrap().source_type = Some("github_push".into());
            assert_eq!(
                client
                    .annotate_release(authenticated(token, push))
                    .await
                    .unwrap_err()
                    .code(),
                tonic::Code::PermissionDenied
            );
            client
                .annotate_release(authenticated(token, req.clone()))
                .await?
                .into_inner()
                .artifact
                .unwrap()
        } else {
            let mut other = fixture.releases();
            let (one, two) = tokio::join!(
                client.annotate_release(signed(req.clone())),
                other.annotate_release(signed(req.clone())),
            );
            let annotation = one?.into_inner().artifact.unwrap();
            assert_eq!(two?.into_inner().artifact.unwrap().id, annotation.id);
            annotation
        };
        assert_eq!(
            annotation.metadata.contains_key("forest_pr_preview"),
            proposed
        );
        assert!(
            annotation
                .metadata
                .keys()
                .all(|key| !key.starts_with("forest_native_")
                    && !key.contains("sha256")
                    && !key.starts_with("forest_github_"))
        );
        let rows: Vec<(Uuid, Value)> =
            sqlx::query_as("SELECT id,stages FROM release_intents WHERE artifact=$1")
                .bind(artifact)
                .fetch_all(&db)
                .await?;
        if !start {
            assert!(rows.is_empty());
            continue;
        }
        let [(intent, stages)] = rows.as_slice() else {
            anyhow::bail!("expected one intent for {title}")
        };
        let stage = if revision == "c" { "review" } else { "check" };
        assert_eq!(stages[stage]["environment"], "live");
        intent_coordinator::evaluate(&fixture.state, *intent).await?;
        let release: Uuid = sqlx::query_scalar("SELECT release_id FROM release_states WHERE release_intent_id=$1 AND destination_id=$2 AND mode='plan'")
            .bind(intent).bind(destination).fetch_one(&db).await?;
        let files = registry.execution_files(release, artifact, "live").await?;
        assert!(
            files
                .iter()
                .any(|(path, content)| path.ends_with("main.tf") && content == "# comment only")
        );
        if local {
            use forest_persistence::repositories::pr_preview::{
                record_preview_failure_if_pending, record_preview_ready,
            };
            let id = Uuid::parse_str(&annotation.id)?;
            record_preview_ready(&db, id, "live", "edge", "edge summary", "edge diff").await?;
            assert!(
                record_preview_failure_if_pending(&db, id, "live", "second", "execution_failed")
                    .await?
            );
            assert!(!record_preview_failure_if_pending(&db, id, "live", "edge", "stale").await?);
            let results: Value = sqlx::query_scalar(
                "SELECT (metadata->>'forest_pr_plan_results')::jsonb FROM annotations WHERE id=$1",
            )
            .bind(id)
            .fetch_one(&db)
            .await?;
            assert_eq!(results["live"]["edge"]["summary"], "edge summary");
            assert_eq!(results["live"]["second"]["failure"], "execution_failed");
        }
        if revision == "d" {
            // Neither the branch text nor a trusted caller releasing a member's
            // annotation is sufficient to use the destination's credentials.
            sqlx::query("UPDATE annotations SET actor_type='user' WHERE artifact_id=$1")
                .bind(artifact)
                .execute(&db)
                .await?;
            assert!(
                registry
                    .execution_files(release, artifact, "live")
                    .await
                    .is_err()
            );
            sqlx::query("UPDATE annotations SET actor_type='service_account' WHERE artifact_id=$1")
                .bind(artifact)
                .execute(&db)
                .await?;
        }
        if matches!(revision, "d" | "f" | "1" | "2" | "3" | "e" | "4") {
            let saved = [SavedPlan {
                work_dir: ".".into(),
                plan: vec![1],
                lock_file: None,
                has_changes: true,
            }];
            TerraformPlanStore::new(db.clone())
                .save(*intent, destination, &saved)
                .await?;
            if revision != "3" {
                let actions = if revision == "2" {
                    vec!["create", "delete"]
                } else {
                    vec!["update"]
                };
                let reduced = forest_policy::reduce(&json!({
                    "resource_changes": [{"change": {"actions": actions}}]
                }))?;
                ReleasePolicies::new(fixture.state.event_store.clone())
                    .record_plan(release, reduced, 1, saved_plans_digest(&saved))
                    .await?;
            }
        }
        sqlx::query("UPDATE release_states SET status='SUCCEEDED' WHERE release_id=$1")
            .bind(release)
            .execute(&db)
            .await?;
        intent_coordinator::evaluate(&fixture.state, *intent).await?;
        let (status, states): (String, Value) =
            sqlx::query_as("SELECT status,stage_states FROM release_intents WHERE id=$1")
                .bind(intent)
                .fetch_one(&db)
                .await?;
        if proposed {
            assert_eq!(states[stage]["status"], "SUCCEEDED");
            assert!(states[stage]["approval_status"].is_null());
            if stage == "review" {
                assert_eq!(status, "SUCCEEDED");
                let mut replay = req;
                if event.is_some() {
                    // The same PR event can be redelivered after GitHub has
                    // recomputed the test merge; it must not start another run.
                    replay.r#ref.as_mut().unwrap().commit_sha = "f".repeat(40);
                }
                let retry = client
                    .annotate_release(signed(replay))
                    .await?
                    .into_inner()
                    .artifact
                    .unwrap();
                assert_eq!(retry.id, annotation.id);
                assert_eq!(
                    sqlx::query_scalar::<_, i64>(
                        "SELECT count(*) FROM release_intents WHERE artifact=$1"
                    )
                    .bind(artifact)
                    .fetch_one(&db)
                    .await?,
                    1
                );
            }
        } else if matches!(revision, "f" | "2" | "3") {
            assert_eq!(states[stage]["status"], "SUCCEEDED");
            assert_eq!(states[stage]["approval_status"], "APPROVED");
            assert_eq!(
                states[stage]["approval_reason"],
                "auto-approved by policy: GitHub merge"
            );
            assert_eq!(states["pause"]["status"], "ACTIVE");
        } else {
            assert_eq!(status, "ACTIVE");
            assert_eq!(states[stage]["approval_status"], "AWAITING_APPROVAL");
            assert!(states[stage]["approval_reason"].is_null());
            assert_eq!(states["publish"]["status"], "PENDING");
        }
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM release_states WHERE release_intent_id=$1 AND mode='deploy'"
            )
            .bind(intent)
            .fetch_one(&db)
            .await?,
            0
        );
    }
    Ok(())
}
