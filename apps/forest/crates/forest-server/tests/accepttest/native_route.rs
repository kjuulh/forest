use std::time::Duration;

use forest_domain::native_route::{Catalog, Refused};
use forest_server::{
    actor::Actor,
    intent_coordinator,
    release_drain::ReleaseDrain,
    runner_manager::RunnerManager,
    scheduler::Scheduler,
    services::{
        artifact_staging_registry::ArtifactStagingRegistryState,
        release_event_store::ReleaseEventStoreState,
        release_pipeline::ReleasePipelineRegistryState,
        release_registry::{ReleaseRegistryState, Routing},
    },
};
use serde_json::json;
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::fixtures::{RESTRICTED_FIXTURE_SERVICE_ACCOUNT_KEY, isolated_fixture};
use forest_grpc_interface::ReleaseRequest;

// The first enabled pipeline is dev; only the approved production artifact may select prod.
#[sqlx::test(migrations = "./migrations")]
async fn only_the_pinned_pipeline_is_queued_and_revocation_stops_dispatch(
    db: sqlx::PgPool,
) -> anyhow::Result<()> {
    exercise_route(db, false).await
}

#[sqlx::test(migrations = "./migrations")]
async fn a_disappearing_destination_fails_the_protected_job(
    db: sqlx::PgPool,
) -> anyhow::Result<()> {
    exercise_route(db, true).await
}

async fn exercise_route(db: sqlx::PgPool, remove_target: bool) -> anyhow::Result<()> {
    let project = Uuid::now_v7();
    let env = Uuid::now_v7();
    let dest = Uuid::now_v7();
    let pipeline = Uuid::now_v7();
    let artifact = Uuid::now_v7();
    let annotation = Uuid::now_v7();
    let actor = Actor::User {
        user_id: Uuid::now_v7(),
    };
    let reference = json!({"repo_url":"https://github.com/example/platform","commit_branch":"prod","commit_sha":"c".repeat(40)});
    let item = json!({"env":"prod","destination":"^platform-prod$","destination_type":"forest/terraform@1"});
    let stages = json!({"plan-platform-prod":{"type":"plan","environment":"prod"},"deploy-platform-prod":{"type":"deploy","environment":"prod","depends_on":["plan-platform-prod"]}});
    sqlx::query("INSERT INTO organisations (id,name) VALUES (gen_random_uuid(),'example')")
        .execute(&db)
        .await?;
    sqlx::query("INSERT INTO projects (id, organisation,project) VALUES ($1,'example','platform')")
        .bind(project)
        .execute(&db)
        .await?;
    sqlx::query("INSERT INTO environments (id,organisation,name) VALUES ($1,'example','prod')")
        .bind(env)
        .execute(&db)
        .await?;
    sqlx::query("INSERT INTO destinations (id,name,environment,organisation,type_organisation,type_name,type_version,metadata,environment_id) VALUES ($1,'platform-prod','prod','example','forest','terraform',1,'{}',$2)").bind(dest).bind(env).execute(&db).await?;
    sqlx::query("INSERT INTO release_pipelines (id,project_id,name,stages) VALUES ($1,$2,'platform-prod',$3),(gen_random_uuid(),$2,'platform-dev',$4)")
        .bind(pipeline).bind(project).bind(&stages).bind(json!({"dev":{"type":"deploy","environment":"dev"}})).execute(&db).await?;
    sqlx::query("INSERT INTO annotations (id,slug,artifact_id,metadata,source,context,project_id,ref,deployment_items) VALUES ($1,'a',$2,'{}','{}','{}',$3,$4,$5)")
        .bind(annotation).bind(artifact).bind(project).bind(&reference).bind(json!([item])).execute(&db).await?;
    sqlx::query("INSERT INTO artifacts (id,artifact_id) VALUES ($1,$1)")
        .bind(artifact)
        .execute(&db)
        .await?;
    let mut files = serde_json::Map::new();
    for (name, content) in [
        (".terraform.lock.hcl", "# lock".to_owned()),
        ("forest/config.json", item.to_string()),
        ("main.tf", "terraform { backend \"http\" {} }".to_owned()),
    ] {
        files.insert(
            name.into(),
            json!(format!("{:x}", Sha256::digest(&content))),
        );
        sqlx::query(
            "WITH blob AS (INSERT INTO blob_storage (content) VALUES ($1) RETURNING id)
            INSERT INTO artifact_files (artifact_staging_id,env,destination,file_name,file_content)
            SELECT $2,'prod','^platform-prod$',$3,id FROM blob",
        )
        .bind(content)
        .bind(artifact)
        .bind(format!("prod/^platform-prod$/forest/terraform@1/{name}"))
        .execute(&db)
        .await?;
    }
    let mut rows = json!([{
        "organisation":"example","project":"platform","project_id":project,"repository":reference["repo_url"],"git_ref":"refs/heads/prod",
        "environment":"prod","environment_id":env,"destination":"platform-prod","destination_id":dest,"pipeline_id":pipeline
    }]);
    let catalog = Catalog::parse(&serde_json::to_vec(&rows)?)?;
    let fixture = isolated_fixture(db.clone(), Some(catalog)).await?;
    let mut req = tonic::Request::new(ReleaseRequest {
        artifact_id: artifact.to_string(),
        environments: vec!["prod".into()],
        use_pipeline: true,
        ..Default::default()
    });
    req.metadata_mut().insert(
        "authorization",
        format!("Bearer {RESTRICTED_FIXTURE_SERVICE_ACCOUNT_KEY}").parse()?,
    );
    let status = fixture.releases().release(req).await.unwrap_err();
    assert_eq!(status.code(), tonic::Code::FailedPrecondition);
    assert!(
        status
            .message()
            .contains("native_route_mismatch: no approved source"),
        "{status}"
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM release_intents")
            .fetch_one(&db)
            .await?,
        0
    );
    let mut state = fixture.state;
    rows[0]["approved"] =
        json!({"artifact_id":artifact,"commit":reference["commit_sha"],"files":files});
    state.config.native_routes = Catalog::parse(&serde_json::to_vec(&rows)?)?;
    let registry = state.release_registry();
    let events = state.release_event_store();
    let pipelines = state.release_pipeline_registry();
    let request = |env: &str, mode, force| {
        registry.release(
            &artifact,
            vec![],
            vec![env.to_owned()],
            &actor,
            &events,
            force,
            mode,
            &pipelines,
        )
    };
    let explicit = Routing::Explicit(true);
    for (name, mode, force) in [
        ("dev", explicit, false),
        ("prod", Routing::Trigger(true), false),
        ("prod", Routing::Explicit(false), false),
        ("prod", explicit, true),
    ] {
        let error = request(name, mode, force)
            .await
            .err()
            .expect("bypass rejected");
        assert!(error.is::<Refused>(), "{error:#}");
    }
    sqlx::query("UPDATE release_pipelines SET stages=$1 WHERE name='platform-dev'")
        .bind(&stages)
        .execute(&db)
        .await?;
    assert!(
        request("prod", explicit, false)
            .await
            .err()
            .unwrap()
            .is::<Refused>()
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM release_intents")
            .fetch_one(&db)
            .await?,
        0
    );
    check_unrelated_pipeline(&state, &actor).await?;
    let intent = request("prod", explicit, false).await?.release_intent_id;
    assert_eq!(
        request("prod", explicit, false).await?.release_intent_id,
        intent
    );
    intent_coordinator::evaluate(&state, intent).await?;
    let (release, target, stage): (Uuid, Uuid, String) = sqlx::query_as(
        "SELECT release_id,destination_id,stage_id FROM release_states WHERE release_intent_id=$1",
    )
    .bind(intent)
    .fetch_one(&db)
    .await?;
    assert_eq!((target, stage.as_str()), (dest, "plan-platform-prod"));
    let job = forest_persistence::native_route::dispatch(&db, release).await?;
    assert!(job.stages.is_some());
    let route = state
        .config
        .native_routes
        .select(project, &["prod".into()], &[], true)?;
    route.check_dispatch("plan", job.stage.as_deref(), &job.states.unwrap(), release)?;
    let reader = state.artifact_staging_registry();
    let snapshot = reader.execution_files(release, artifact, "prod").await?;
    sqlx::query("UPDATE blob_storage SET content='changed' WHERE id IN (SELECT file_content FROM artifact_files WHERE artifact_staging_id=$1 AND file_name LIKE '%/main.tf')")
        .bind(artifact).execute(&db).await?;
    assert!(
        snapshot
            .iter()
            .any(|(path, bytes)| path.ends_with("main.tf") && bytes.contains("backend"))
    );
    let changed = reader
        .execution_files(release, artifact, "prod")
        .await
        .unwrap_err();
    assert!(changed.is::<Refused>(), "{changed:#}");
    if remove_target {
        sqlx::query("DELETE FROM destinations WHERE id=$1")
            .bind(dest)
            .execute(&db)
            .await?;
    } else {
        sqlx::query("UPDATE release_pipelines SET enabled=false WHERE id=$1")
            .bind(pipeline)
            .execute(&db)
            .await?;
    }
    let scheduler = Scheduler::new(
        &state,
        RunnerManager::new(),
        true,
        ReleaseDrain::with_graces(
            Duration::from_secs(5),
            Duration::from_secs(1),
            Duration::from_secs(1),
        ),
    );
    scheduler.dispatch(release);
    tokio::time::timeout(Duration::from_secs(10), async {
        while scheduler.drain().in_flight() > 0 {
            tokio::task::yield_now().await;
        }
    })
    .await?;
    let denied = events.get_release_state(&release).await?;
    assert_eq!(denied.status, "FAILED");
    let reason = denied.error_message.unwrap();
    let expected = if remove_target {
        "native destination disappeared"
    } else {
        "missing or ambiguous native project"
    };
    assert!(
        reason.contains("native_route_mismatch") && reason.contains(expected),
        "{reason}"
    );
    assert!(denied.runner_id.is_none());
    Ok(())
}

async fn check_unrelated_pipeline(
    state: &forest_server::State,
    actor: &Actor,
) -> anyhow::Result<()> {
    let db = &state.db;
    let project = Uuid::now_v7();
    let artifact = Uuid::now_v7();
    sqlx::query("INSERT INTO projects (id, organisation,project) VALUES ($1,'example','ordinary')")
        .bind(project)
        .execute(db)
        .await?;
    sqlx::query("INSERT INTO release_pipelines (project_id,name,stages) VALUES ($1,'ordinary',$2)")
        .bind(project).bind(json!({"dev":{"type":"deploy","environment":"dev"},"later":{"type":"deploy","environment":"prod","depends_on":["dev"]}})).execute(db).await?;
    sqlx::query("INSERT INTO annotations (slug,artifact_id,metadata,source,context,project_id,ref,deployment_items) VALUES ('ordinary',$1,'{}','{}','{}',$2,'{}',$3)")
        .bind(artifact).bind(project).bind(json!([{"env":"prod","destination":"^.*$","destination_type":"forest/terraform@1"}])).execute(db).await?;
    let registry = state.release_registry();
    let events = state.release_event_store();
    let pipelines = state.release_pipeline_registry();
    let request = || {
        registry.release(
            &artifact,
            vec![],
            vec![],
            actor,
            &events,
            false,
            Routing::Explicit(true),
            &pipelines,
        )
    };
    assert!(request().await.err().unwrap().is::<Refused>());
    sqlx::query("UPDATE annotations SET deployment_items=$1 WHERE artifact_id=$2")
        .bind(
            json!([{"env":"prod","destination":"^other$","destination_type":"forest/terraform@1"}]),
        )
        .bind(artifact)
        .execute(db)
        .await?;
    let ordinary = request().await?;
    assert_eq!(ordinary.project, "ordinary");

    // The coordinator owns malformed declarations when no stage can reach a reserved target.
    let unrelated = Uuid::now_v7();
    sqlx::query("INSERT INTO annotations (slug,artifact_id,metadata,source,context,project_id,ref,deployment_items) VALUES ('unreadable',$1,'{}','{}','{}',$2,'{}','{}')")
        .bind(unrelated).bind(project).execute(db).await?;
    sqlx::query("UPDATE release_pipelines SET stages=$1 WHERE project_id=$2")
        .bind(json!({"dev":{"type":"deploy","environment":"dev"}}))
        .bind(project)
        .execute(db)
        .await?;
    let admitted = registry
        .release(
            &unrelated,
            vec![],
            vec![],
            actor,
            &events,
            false,
            Routing::Explicit(true),
            &pipelines,
        )
        .await?;
    assert_ne!(admitted.release_intent_id, ordinary.release_intent_id);
    sqlx::query("UPDATE release_pipelines SET stages=$1 WHERE name='platform-dev'")
        .bind(json!({"dev":{"type":"deploy","environment":"dev"}}))
        .execute(db)
        .await?;
    Ok(())
}
