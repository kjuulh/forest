use std::collections::{BTreeMap, HashMap};

use forest_grpc_interface::{
    AnnotateReleaseRequest, ArtifactContext, BeginUploadArtifactRequest, CommitArtifactRequest,
    Project, Ref, Source, UploadArtifactRequest,
};
use forest_server::{
    intent_coordinator, services::artifact_staging_registry::ArtifactStagingRegistryState,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::fixtures::{RESTRICTED_FIXTURE_SERVICE_ACCOUNT_KEY, isolated_fixture};

fn signed<T>(body: T) -> tonic::Request<T> {
    let mut request = tonic::Request::new(body);
    request.metadata_mut().insert(
        "authorization",
        format!("Bearer {RESTRICTED_FIXTURE_SERVICE_ACCOUNT_KEY}")
            .parse()
            .unwrap(),
    );
    request
}

#[sqlx::test(migrations = "./migrations")]
async fn github_source_deliveries_select_exactly_one_pipeline_and_cannot_replay(
    db: sqlx::PgPool,
) -> anyhow::Result<()> {
    verify_github_source_delivery(db, false).await
}

#[sqlx::test(migrations = "./migrations")]
async fn github_push_and_preview_accept_private_input_only_destinations(
    db: sqlx::PgPool,
) -> anyhow::Result<()> {
    verify_github_source_delivery(db, true).await
}

async fn verify_github_source_delivery(db: sqlx::PgPool, private_only: bool) -> anyhow::Result<()> {
    let fixture =
        isolated_fixture(db.clone(), Some(RESTRICTED_FIXTURE_SERVICE_ACCOUNT_KEY)).await?;
    let project = Uuid::now_v7();
    let source = json!({"project":"infrastructure-aws","repository":"tools/cloud","repository_id":792,"installation_id":35,"branch":"main"}).to_string();
    let pinned = Uuid::now_v7();
    let env = Uuid::now_v7();
    sqlx::query("INSERT INTO organisations(id,name) VALUES(gen_random_uuid(),'understory')")
        .execute(&db)
        .await?;
    sqlx::query("INSERT INTO projects(id,organisation,project) VALUES($1,'understory','infrastructure-aws')").bind(project).execute(&db).await?;
    sqlx::query("INSERT INTO environments(id,organisation,name) VALUES($1,'understory','aws')")
        .bind(env)
        .execute(&db)
        .await?;
    let mut inputs = json!({"forest_release_project_id":project,"terraform_lock_file":"require","forest_github_source":source,
        "forest_native_preview":"required",
        "forest_opentofu_versions":json!([{"project_id":project,"environment":"aws","version":"1.13.11"}]).to_string()});
    if private_only {
        inputs["forest_plan_private_inputs_secret"] =
            json!("secret://understory/forest-aws-inputs-plan");
        inputs["forest_apply_private_inputs_secret"] =
            json!("secret://understory/forest-aws-inputs-apply");
        inputs["forest_preview_private_inputs_secret"] =
            json!("secret://understory/forest-aws-inputs-preview");
    } else {
        inputs["forest_plan_secret"] = json!("secret://understory/plan");
        inputs["forest_apply_secret"] = json!("secret://understory/apply");
    }
    sqlx::query("INSERT INTO destinations(id,name,organisation,environment,environment_id,type_organisation,type_name,type_version,metadata) VALUES($3,'aws','understory','aws',$1,'forest','terraform',1,$2)")
        .bind(env).bind(&inputs).bind(pinned).execute(&db).await?;
    sqlx::query("INSERT INTO policies(project_id,name,policy_type,config) VALUES($1,'native-aws-branch','branch_restriction',$2),($1,'deny','branch_restriction',$3)")
        .bind(project).bind(json!({"target_environment":"aws","branch_pattern":"^main$"})).bind(json!({"target_environment":"aws","branch_pattern":"^dev$"})).execute(&db).await?;
    for (name, kind, stages) in [
        (
            "aws-preview",
            "github_pr_preview",
            json!({"plan-aws":{"type":"plan","environment":"aws","auto_approve":true}}),
        ),
        (
            "aws",
            "github_native_push",
            json!({"plan-aws":{"type":"plan","environment":"aws"},"deploy-aws":{"type":"deploy","environment":"aws","depends_on":["plan-aws"]}}),
        ),
    ] {
        sqlx::query("INSERT INTO release_pipelines(id,project_id,name,stages) VALUES(gen_random_uuid(),$1,$2,$3)").bind(project).bind(name).bind(stages).execute(&db).await?;
        sqlx::query("INSERT INTO triggers(project_id,name,branch_pattern,source_type_pattern,target_environments,use_pipeline) VALUES($1,$2,'^main$',$3,ARRAY['aws'],true)").bind(project).bind(name).bind(format!("^{kind}$")).execute(&db).await?;
    }
    let registry = fixture.state.artifact_staging_registry();
    let mut client = fixture.releases();
    let mut uploader = fixture.artifacts();
    for (preview, protected_lock, revision) in
        [(false, true, "a"), (true, true, "b"), (true, false, "e")]
    {
        let upload_id = uploader
            .begin_upload_artifact(signed(BeginUploadArtifactRequest {}))
            .await?
            .into_inner()
            .upload_id;
        let mut uploads = Vec::new();
        let mut files = BTreeMap::new();
        for (name, body) in [
            (".terraform.lock.hcl", "# pinned"),
            ("main.tf", "terraform {}"),
            (
                "forest/config.json",
                r#"{"config":null,"destination":"^aws$","destination_type":"forest/terraform@1","env":"aws"}"#,
            ),
        ] {
            uploads.push(UploadArtifactRequest {
                upload_id: upload_id.clone(),
                file_name: format!("aws/^aws$/forest/terraform@1/{name}"),
                file_content: body.into(),
                env: "aws".into(),
                destination: "^aws$".into(),
                category: "deployment".into(),
            });
            files.insert(name, format!("{:x}", Sha256::digest(body)));
        }
        uploader
            .upload_artifact(signed(tokio_stream::iter(uploads)))
            .await?;
        let artifact = Uuid::parse_str(
            &uploader
                .commit_artifact(signed(CommitArtifactRequest { upload_id }))
                .await?
                .into_inner()
                .artifact_id,
        )?;
        let mut metadata: HashMap<String, String> = HashMap::from([
            ("forest_native_files".into(), serde_json::to_string(&files)?),
            ("forest_native_destination".into(), "aws".into()),
            ("forest_native_repository_id".into(), "792".into()),
            ("forest_native_installation_id".into(), "35".into()),
            (
                "forest_github_source_sha256".into(),
                format!("{:x}", Sha256::digest(&source)),
            ),
        ]);
        let sha = revision.repeat(40);
        if preview {
            metadata.insert(
                "forest_github_protected_lock".into(),
                protected_lock.to_string(),
            );
            for (key, value) in [
                ("preview", "native".to_owned()),
                ("head", "c".repeat(40)),
                ("base", "d".repeat(40)),
                ("candidate", sha.clone()),
                ("repository_id", "792".into()),
                ("installation_id", "35".into()),
                ("number", "7".into()),
                ("target_branch", "main".into()),
            ] {
                metadata.insert(format!("forest_pr_{key}"), value);
            }
        }
        let req = AnnotateReleaseRequest {
            artifact_id: artifact.to_string(),
            metadata,
            project: Some(Project {
                organisation: "understory".into(),
                project: "infrastructure-aws".into(),
                ..Default::default()
            }),
            source: Some(Source {
                source_type: Some(
                    if preview {
                        "github_pr_preview"
                    } else {
                        "github_native_push"
                    }
                    .into(),
                ),
                ..Default::default()
            }),
            context: Some(ArtifactContext {
                title: "signed revision".into(),
                ..Default::default()
            }),
            r#ref: Some(Ref {
                commit_sha: sha,
                branch: Some("main".into()),
                repo_url: Some("https://github.com/tools/cloud".into()),
                ..Default::default()
            }),
            annotation_only: false,
        };
        if !preview {
            let unsigned = client.annotate_release(req.clone()).await.unwrap_err();
            assert_eq!(unsigned.code(), tonic::Code::Unauthenticated);
            let mut wrong = req.clone();
            wrong.r#ref.as_mut().unwrap().branch = Some("feature/main".into());
            let rejected = client.annotate_release(signed(wrong)).await.unwrap_err();
            assert_eq!(rejected.code(), tonic::Code::FailedPrecondition);
            let blocked = client
                .annotate_release(signed(req.clone()))
                .await
                .unwrap_err();
            assert_eq!(blocked.code(), tonic::Code::FailedPrecondition);
            assert_eq!(
                sqlx::query_scalar::<_, i64>("SELECT count(*) FROM release_intents")
                    .fetch_one(&db)
                    .await?,
                0
            );
            sqlx::query("UPDATE policies SET enabled=false WHERE name='deny'")
                .execute(&db)
                .await?;
            sqlx::query("UPDATE triggers SET branch_pattern='.*' WHERE name='aws'")
                .execute(&db)
                .await?;
            let broad = client
                .annotate_release(signed(req.clone()))
                .await
                .unwrap_err();
            assert_eq!(broad.code(), tonic::Code::FailedPrecondition);
            sqlx::query("UPDATE triggers SET branch_pattern='^main$' WHERE name='aws'")
                .execute(&db)
                .await?;
            let mut other = req.clone();
            other.r#ref.as_mut().unwrap().branch = Some("feature/main".into());
            let denied = client.annotate_release(signed(other)).await.unwrap_err();
            assert_eq!(denied.code(), tonic::Code::FailedPrecondition);
        }
        if private_only && protected_lock {
            sqlx::query("UPDATE destinations SET metadata=metadata-'forest_apply_private_inputs_secret' WHERE id=$1")
                .bind(pinned)
                .execute(&db)
                .await?;
            let denied = client
                .annotate_release(signed(req.clone()))
                .await
                .unwrap_err();
            assert_eq!(denied.code(), tonic::Code::FailedPrecondition);
            sqlx::query("UPDATE destinations SET metadata=$2 WHERE id=$1")
                .bind(pinned)
                .bind(&inputs)
                .execute(&db)
                .await?;
        }
        let first = client
            .annotate_release(signed(req.clone()))
            .await?
            .into_inner()
            .artifact
            .unwrap();
        let mut described = req;
        described
            .metadata
            .insert("forest.pr.title".into(), "Renamed since".into());
        described.context.as_mut().unwrap().title = "Renamed since".into();
        described.r#ref.as_mut().unwrap().commit_message = Some("looked up on retry".into());
        let retry = client
            .annotate_release(signed(described))
            .await?
            .into_inner()
            .artifact
            .unwrap();
        assert_eq!(first.slug, retry.slug);
        let rows: Vec<(Uuid, Value)> =
            sqlx::query_as("SELECT id,stages FROM release_intents WHERE artifact=$1")
                .bind(artifact)
                .fetch_all(&db)
                .await?;
        let [(intent, stages)] = rows.as_slice() else {
            anyhow::bail!("expected one intent")
        };
        assert_eq!(stages["plan-aws"]["auto_approve"], preview);
        assert_eq!(
            stages["plan-aws"]["forest_github_destination"],
            json!(pinned)
        );
        assert_eq!(stages.get("deploy-aws").is_some(), !preview);
        intent_coordinator::evaluate(&fixture.state, *intent).await?;
        let release: Uuid = sqlx::query_scalar(
            "SELECT release_id FROM release_states WHERE release_intent_id=$1 AND mode='plan'",
        )
        .bind(intent)
        .fetch_one(&db)
        .await?;
        if !protected_lock {
            let refusal = registry
                .execution_files(release, artifact, "aws")
                .await
                .unwrap_err();
            assert!(
                refusal
                    .to_string()
                    .contains("protected branch provider lock"),
                "{refusal}"
            );
            continue;
        }
        let verified = registry.execution_files(release, artifact, "aws").await?;
        assert!(
            verified
                .iter()
                .any(|(path, content)| path.ends_with("main.tf") && content == "terraform {}")
        );
        sqlx::query("UPDATE destinations SET metadata=metadata-'forest_github_source' WHERE environment_id=$1").bind(env).execute(&db).await?;
        assert!(
            registry
                .execution_files(release, artifact, "aws")
                .await
                .is_err()
        );
        sqlx::query("UPDATE destinations SET metadata=$2 WHERE environment_id=$1")
            .bind(env)
            .bind(&inputs)
            .execute(&db)
            .await?;
        sqlx::query("UPDATE policies SET enabled=true WHERE name='deny'")
            .execute(&db)
            .await?;
        assert!(
            registry
                .execution_files(release, artifact, "aws")
                .await
                .is_err()
        );
        sqlx::query("UPDATE policies SET enabled=false WHERE name='deny'")
            .execute(&db)
            .await?;

        // Drive the coordinator from the successful plan result, without
        // ever starting an infrastructure worker in the admission fixture.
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
        if preview {
            assert_eq!(status, "SUCCEEDED");
            assert!(states["plan-aws"]["approval_status"].is_null());
        } else {
            assert_eq!(status, "ACTIVE");
            assert_eq!(states["plan-aws"]["approval_status"], "AWAITING_APPROVAL");
            assert_eq!(states["deploy-aws"]["status"], "PENDING");
        }
        let deploys: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM release_states WHERE release_intent_id=$1 AND mode='deploy'",
        )
        .bind(intent)
        .fetch_one(&db)
        .await?;
        assert_eq!(deploys, 0);
    }
    Ok(())
}
