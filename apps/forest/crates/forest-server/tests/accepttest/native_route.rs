use std::time::Duration;

use forest_domain::native_route::{Catalog, Refused};
use forest_server::{
    actor::Actor,
    intent_coordinator,
    release_drain::ReleaseDrain,
    runner_manager::RunnerManager,
    scheduler::Scheduler,
    services::{
        artifact_staging_registry::{ArtifactStagingRegistryState, StagingArtifactID},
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
    exercise_route(db, false, false).await
}

#[sqlx::test(migrations = "./migrations")]
async fn a_disappearing_destination_fails_the_protected_job(
    db: sqlx::PgPool,
) -> anyhow::Result<()> {
    exercise_route(db, true, false).await
}

#[sqlx::test(migrations = "./migrations")]
async fn intake_has_no_deployable_files_or_approval_and_cannot_replay_after_cutover(
    db: sqlx::PgPool,
) -> anyhow::Result<()> {
    exercise_route(db, false, true).await
}

async fn exercise_route(db: sqlx::PgPool, remove_target: bool, intake: bool) -> anyhow::Result<()> {
    let project = Uuid::now_v7();
    let env = Uuid::now_v7();
    let dest = Uuid::now_v7();
    let pipeline = Uuid::now_v7();
    let upload = Uuid::now_v7();
    let artifact = Uuid::now_v7();
    let annotation = Uuid::now_v7();
    let actor = Actor::User {
        user_id: Uuid::now_v7(),
    };
    let reference = json!({"repo_url":"https://github.com/understory-io/infrastructure-platform","commit_branch":"prod","commit_sha":"c".repeat(40)});
    let item = json!({"env":"prod","destination":"^platform-prod$","destination_type":"forest/terraform@1"});
    let mut stages = json!({"plan-platform-prod":{"type":"plan","environment":"prod"},"deploy-platform-prod":{"type":"deploy","environment":"prod","depends_on":["plan-platform-prod"]}});
    if intake {
        stages
            .as_object_mut()
            .unwrap()
            .remove("deploy-platform-prod");
    }
    sqlx::query("INSERT INTO organisations (id,name) VALUES (gen_random_uuid(),'understory')")
        .execute(&db)
        .await?;
    sqlx::query("INSERT INTO projects (id, organisation,project) VALUES ($1,'understory','infrastructure-platform')")
        .bind(project)
        .execute(&db)
        .await?;
    sqlx::query("INSERT INTO environments (id,organisation,name) VALUES ($1,'understory','prod')")
        .bind(env)
        .execute(&db)
        .await?;
    sqlx::query("INSERT INTO destinations (id,name,environment,organisation,type_organisation,type_name,type_version,metadata,environment_id) VALUES ($1,'platform-prod','prod','understory','forest','terraform',1,'{}',$2)").bind(dest).bind(env).execute(&db).await?;
    sqlx::query("INSERT INTO release_pipelines (id,project_id,name,stages) VALUES ($1,$2,'platform-prod',$3),(gen_random_uuid(),$2,'platform-dev',$4)")
        .bind(pipeline).bind(project).bind(&stages).bind(json!({"dev":{"type":"deploy","environment":"dev"}})).execute(&db).await?;
    sqlx::query("INSERT INTO annotations (id,slug,artifact_id,metadata,source,context,project_id,ref,deployment_items) VALUES ($1,'a',$2,'{}','{}','{}',$3,$4,$5)")
        .bind(annotation).bind(artifact).bind(project).bind(&reference).bind(json!([item])).execute(&db).await?;
    sqlx::query("INSERT INTO artifacts (id,artifact_id) VALUES ($1,$2)")
        .bind(artifact)
        .bind(upload)
        .execute(&db)
        .await?;
    let mut files = serde_json::Map::new();
    let zip = "layers/collector.zip";
    let raw = b"PK\x03\x04\0\xff";
    let wire = forest_manifest::native_asset::encode_zip(zip, raw).unwrap();
    let zip_path = format!("prod/^platform-prod$/forest/terraform@1/{zip}");
    for (name, content) in [
        (zip, wire.clone()),
        (".terraform.lock.hcl", "# lock".to_owned()),
        ("forest/config.json", item.to_string()),
        ("main.tf", "terraform { backend \"http\" {} }".to_owned()),
    ] {
        let body = if name == zip {
            raw.as_slice()
        } else {
            content.as_bytes()
        };
        files.insert(name.into(), json!(format!("{:x}", Sha256::digest(body))));
        sqlx::query(
            "WITH blob AS (INSERT INTO blob_storage (content) VALUES ($1) RETURNING id)
            INSERT INTO artifact_files (artifact_staging_id,env,destination,file_name,file_content)
            SELECT $2,'prod','^platform-prod$',$3,id FROM blob",
        )
        .bind(content)
        .bind(upload)
        .bind(format!("prod/^platform-prod$/forest/terraform@1/{name}"))
        .execute(&db)
        .await?;
    }
    let mut rows = json!([{
        "organisation":"understory","project":"infrastructure-platform","project_id":project,"repository":reference["repo_url"],"git_ref":"refs/heads/prod",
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
    if intake {
        rows[0]["approved"]["intake_sha256"] = json!("d".repeat(64));
    }
    state.config.native_routes = Catalog::load::<Refused>(&serde_json::to_vec(&rows)?, |_| {
        Ok(chrono::Utc::now() + chrono::Duration::minutes(10))
    })?;
    // An alias can already exist when the operator approves the intake.
    let staging = StagingArtifactID::try_from(format!("0.{upload}"))?;
    let alias = if intake {
        Some(
            state
                .artifact_staging_registry()
                .commit_staging(&staging)
                .await?,
        )
    } else {
        None
    };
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
    if intake {
        for metadata in [
            json!({}),
            json!({"forest_native_preview":"off"}),
            json!({"forest_native_preview":"required","input":"secret://understory/value"}),
        ] {
            sqlx::query("UPDATE destinations SET metadata=$1 WHERE id=$2")
                .bind(metadata)
                .bind(dest)
                .execute(&db)
                .await?;
            let denied = request("prod", explicit, false)
                .await
                .err()
                .expect("invalid intake");
            assert!(denied.is::<Refused>(), "{denied:#}");
        }
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM release_intents WHERE artifact=$1")
                .bind(artifact)
                .fetch_one(&db)
                .await?,
            0
        );
        // Correcting the marker must still permit this exact upload to be used.
        sqlx::query("UPDATE destinations SET metadata=$1 WHERE id=$2")
            .bind(json!({"forest_native_preview":"required"}))
            .bind(dest)
            .execute(&db)
            .await?;
        sqlx::query("UPDATE release_pipelines SET enabled=false WHERE id=$1")
            .bind(pipeline)
            .execute(&db)
            .await?;
        let denied = request("prod", explicit, false)
            .await
            .err()
            .expect("disabled intake");
        assert!(denied.is::<Refused>(), "{denied:#}");
        sqlx::query("UPDATE release_pipelines SET enabled=true WHERE id=$1")
            .bind(pipeline)
            .execute(&db)
            .await?;
    }
    let intent = request("prod", explicit, false).await?.release_intent_id;
    if !intake {
        assert_eq!(
            request("prod", explicit, false).await?.release_intent_id,
            intent
        );
    }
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
    let readback = reader
        .get_artifact_files(&artifact, Some("deployment"))
        .await?;
    let asset = readback.iter().find(|f| f.file_name == zip_path).unwrap();
    assert_eq!(
        forest_domain::native_route::verified_bytes(
            &serde_json::from_value(rows[0]["approved"]["files"].clone())?,
            zip,
            &asset.content,
        )?
        .as_ref(),
        raw
    );
    if intake {
        assert!(
            reader
                .execution_files(release, artifact, "prod")
                .await
                .unwrap_err()
                .is::<Refused>()
        );
        sqlx::query("UPDATE release_states SET status='SUCCEEDED' WHERE release_id=$1")
            .bind(release)
            .execute(&db)
            .await?;
        intent_coordinator::evaluate(&state, intent).await?;
        let (status, stages): (String, serde_json::Value) =
            sqlx::query_as("SELECT status,stage_states FROM release_intents WHERE id=$1")
                .bind(intent)
                .fetch_one(&db)
                .await?;
        assert_eq!(status, "SUCCEEDED");
        assert!(stages[&stage]["approval_status"].is_null());
        return check_cutover(&mut state, &actor, rows, &staging, artifact, alias.unwrap()).await;
    }
    let snapshot = reader.execution_files(release, artifact, "prod").await?;
    let change_zip = |body: String| {
        sqlx::query(
            "UPDATE blob_storage SET content=$1 WHERE id IN
             (SELECT file_content FROM artifact_files WHERE artifact_staging_id=$2 AND file_name=$3)",
        )
        .bind(body)
        .bind(upload)
        .bind(&zip_path)
        .execute(&db)
    };
    change_zip("component text\n".into()).await?;
    // The ordinary component transport is text even at this path. Only an
    // approved native execution can require and decode the ZIP envelope.
    let ordinary = reader
        .get_artifact_files(&artifact, Some("deployment"))
        .await?;
    assert!(
        ordinary
            .iter()
            .any(|f| f.file_name == zip_path && f.content == "component text\n")
    );
    assert!(
        reader
            .execution_files(release, artifact, "prod")
            .await
            .unwrap_err()
            .is::<Refused>()
    );
    change_zip(wire.replace("ff", "fe")).await?;
    assert!(
        reader
            .execution_files(release, artifact, "prod")
            .await
            .unwrap_err()
            .is::<Refused>()
    );
    change_zip(wire).await?;
    sqlx::query("UPDATE blob_storage SET content='changed' WHERE id IN (SELECT file_content FROM artifact_files WHERE artifact_staging_id=$1 AND file_name LIKE '%/main.tf')")
        .bind(upload).execute(&db).await?;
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

async fn check_cutover(
    state: &mut forest_server::State,
    actor: &Actor,
    mut rows: serde_json::Value,
    staging: &StagingArtifactID,
    original: Uuid,
    alias: Uuid,
) -> anyhow::Result<()> {
    let db = &state.db;
    let project = rows[0]["project_id"].as_str().unwrap().parse()?;
    state.config.native_routes = Catalog::default();
    let registry = state.release_registry();
    let reader = state.artifact_staging_registry();
    let events = state.release_event_store();
    let pipelines = state.release_pipeline_registry();
    sqlx::query("UPDATE destinations SET metadata='{}' WHERE name='platform-prod'")
        .execute(db)
        .await?;
    sqlx::query("UPDATE release_pipelines SET enabled=false WHERE name='platform-dev'")
        .execute(db)
        .await?;
    sqlx::query("UPDATE release_pipelines SET stages=$1 WHERE name='platform-prod'")
        .bind(json!({
            "plan-platform-prod":{"type":"plan","environment":"prod"},
            "deploy-platform-prod":{"type":"deploy","environment":"prod","depends_on":["plan-platform-prod"]}
        }))
        .execute(db)
        .await?;

    assert!(
        reader
            .commit_staging(staging)
            .await
            .unwrap_err()
            .is::<Refused>()
    );
    assert!(
        reader
            .get_files_for_release(&alias, project, "prod")
            .await
            .unwrap_err()
            .is::<Refused>()
    );

    let copied = fresh_upload(state, actor, staging).await?;
    for candidate in [alias, copied] {
        sqlx::query(
            "INSERT INTO annotations(slug,artifact_id,metadata,source,context,project_id,ref,deployment_items)
             SELECT $1,$2,metadata,source,context,project_id,ref,deployment_items FROM annotations WHERE artifact_id=$3",
        )
        .bind(candidate.to_string())
        .bind(candidate)
        .bind(original)
        .execute(db)
        .await?;
    }
    // Naming a different destination explicitly normally overrides the file
    // declaration. It cannot confer production provenance on a copied root.
    sqlx::query(
        "INSERT INTO destinations(id,name,environment,organisation,type_organisation,type_name,type_version,metadata,environment_id)
         SELECT gen_random_uuid(),'other',environment,organisation,type_organisation,type_name,type_version,'{}',environment_id
         FROM destinations WHERE name='platform-prod'",
    )
    .execute(db)
    .await?;
    let rehomed = registry
        .release(
            &copied,
            vec!["other".into()],
            vec![],
            actor,
            &events,
            true,
            Routing::Explicit(false),
            &pipelines,
        )
        .await
        .err()
        .expect("a new target is not a new build");
    assert!(rehomed.is::<Refused>(), "{rehomed:#}");
    assert!(
        reader
            .get_files_for_release(&copied, project, "prod")
            .await
            .unwrap_err()
            .is::<Refused>()
    );
    for (candidate, pipeline, force) in [
        (original, true, true),
        (alias, true, false),
        (copied, false, true),
        (copied, true, false),
    ] {
        let replay = registry
            .release(
                &candidate,
                vec![],
                vec!["prod".into()],
                actor,
                &events,
                force,
                Routing::Explicit(pipeline),
                &pipelines,
            )
            .await
            .err()
            .expect("cutover alone cannot make intake deployable");
        assert!(replay.is::<Refused>(), "{replay:#}");
    }
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM release_intents WHERE artifact IN ($1,$2,$3)"
        )
        .bind(original)
        .bind(alias)
        .bind(copied)
        .fetch_one(db)
        .await?,
        1
    );

    // Even queued work created before enrollment needs its own production
    // receipt. A copied upload and a direct intent do not supply one.
    let queued: Uuid = sqlx::query_scalar(
        "WITH legacy AS (
            INSERT INTO release_intents(artifact,annotation_id,project_id)
            SELECT artifact_id,id,project_id FROM annotations WHERE artifact_id=$1
            RETURNING id,project_id,artifact
         )
         INSERT INTO release_states(release_intent_id,project_id,destination_id,artifact_id)
         SELECT legacy.id,legacy.project_id,d.id,legacy.artifact FROM legacy
         CROSS JOIN destinations d WHERE d.name='platform-prod' RETURNING release_id",
    )
    .bind(copied)
    .fetch_one(db)
    .await?;
    let denied = forest_persistence::native_route::dispatch(db, queued)
        .await
        .err()
        .expect("queued work still requires provenance");
    assert!(denied.is::<Refused>());
    assert!(
        reader
            .execution_files(queued, copied, "prod")
            .await
            .unwrap_err()
            .is::<Refused>()
    );
    sqlx::query("UPDATE release_states SET status='CANCELLED' WHERE release_id=$1")
        .bind(queued)
        .execute(db)
        .await?;

    // A prior intake does not quarantine unrelated pipelines in the same org.
    let ordinary = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO annotations(slug,artifact_id,metadata,source,context,project_id,ref,deployment_items)
         SELECT 'unrelated-after-cutover',$1,metadata,source,context,project_id,ref,deployment_items
         FROM annotations WHERE slug='ordinary'",
    )
    .bind(ordinary)
    .execute(db)
    .await?;
    registry
        .release(
            &ordinary,
            vec![],
            vec![],
            actor,
            &events,
            false,
            Routing::Explicit(true),
            &pipelines,
        )
        .await?;

    independent_template_release(state, staging, original).await?;

    // A new operator approval still cannot promote an alias. Only a separate
    // upload and its own exact production attestation can start a new plan.
    rows[0]["approved"]
        .as_object_mut()
        .unwrap()
        .remove("intake_sha256");
    for candidate in [alias, copied] {
        rows[0]["approved"]["artifact_id"] = json!(candidate);
        state.config.native_routes = Catalog::parse(&serde_json::to_vec(&rows)?)?;
        let result = state
            .release_registry()
            .release(
                &candidate,
                vec![],
                vec!["prod".into()],
                actor,
                &events,
                false,
                Routing::Explicit(true),
                &pipelines,
            )
            .await;
        if candidate == alias {
            assert!(
                result
                    .err()
                    .expect("burn survives approval")
                    .is::<Refused>()
            );
            continue;
        }
        let intent = result?.release_intent_id;
        intent_coordinator::evaluate(state, intent).await?;
        let (release, stage): (Uuid, String) = sqlx::query_as(
            "SELECT release_id,stage_id FROM release_states WHERE release_intent_id=$1 AND artifact_id=$2",
        )
        .bind(intent)
        .bind(copied)
        .fetch_one(db)
        .await?;
        assert_eq!(stage, "plan-platform-prod");
        let files = state
            .artifact_staging_registry()
            .execution_files(release, copied, "prod")
            .await?;
        assert!(files.iter().any(|(path, _)| path.ends_with("main.tf")));
    }
    Ok(())
}

// No shared staging ID, file rows or blob IDs.
async fn fresh_upload(
    state: &forest_server::State,
    actor: &Actor,
    staging: &StagingArtifactID,
) -> anyhow::Result<Uuid> {
    let reader = state.artifact_staging_registry();
    let fresh = reader.create_staging_entry(actor).await?;
    sqlx::query(
        "WITH copies AS (
            SELECT gen_random_uuid() AS id, b.content, f.env, f.destination, f.file_name
            FROM artifact_files f JOIN blob_storage b ON b.id = f.file_content
            WHERE f.artifact_staging_id = $1 AND f.category = 'deployment'
         ), blobs AS (
            INSERT INTO blob_storage(id,content) SELECT id,content FROM copies RETURNING id
         )
         INSERT INTO artifact_files(artifact_staging_id,env,destination,file_name,file_content)
         SELECT $2,env,destination,file_name,id FROM copies JOIN blobs USING(id)",
    )
    .bind(staging.id())
    .bind(fresh.id())
    .execute(&state.db)
    .await?;
    reader.commit_staging(&fresh).await
}

// Same template bytes, project and destination names, but a different tenant.
// Neither admission nor delivery may consult the other organisation's intake.
async fn independent_template_release(
    state: &forest_server::State,
    staging: &StagingArtifactID,
    original: Uuid,
) -> anyhow::Result<()> {
    let db = &state.db;
    let actor = Actor::User {
        user_id: Uuid::now_v7(),
    };
    let artifact = fresh_upload(state, &actor, staging).await?;
    sqlx::query("INSERT INTO organisations(id,name) VALUES(gen_random_uuid(),'independent')")
        .execute(db)
        .await?;
    let project: Uuid = sqlx::query_scalar(
        "INSERT INTO projects(id,organisation,project)
         VALUES(gen_random_uuid(),'independent','infrastructure-platform') RETURNING id",
    )
    .fetch_one(db)
    .await?;
    let dest: Uuid = sqlx::query_scalar(
        "WITH env AS (
            INSERT INTO environments(id,organisation,name)
            VALUES(gen_random_uuid(),'independent','prod') RETURNING id
         )
         INSERT INTO destinations(id,name,environment,organisation,type_organisation,type_name,type_version,metadata,environment_id)
         SELECT gen_random_uuid(),'platform-prod','prod','independent','forest','terraform',1,'{}',id FROM env
         RETURNING id",
    )
    .fetch_one(db)
    .await?;
    sqlx::query(
        "INSERT INTO annotations(slug,artifact_id,metadata,source,context,project_id,ref,deployment_items)
         SELECT 'independent-template',$1,metadata,source,context,$2,ref,deployment_items
         FROM annotations WHERE artifact_id=$3",
    )
    .bind(artifact)
    .bind(project)
    .bind(original)
    .execute(db)
    .await?;
    let intent = state
        .release_registry()
        .release(
            &artifact,
            vec![],
            vec!["prod".into()],
            &actor,
            &state.release_event_store(),
            false,
            Routing::Explicit(false),
            &state.release_pipeline_registry(),
        )
        .await?;
    let release: Uuid = sqlx::query_scalar(
        "SELECT release_id FROM release_states WHERE release_intent_id=$1 AND destination_id=$2",
    )
    .bind(intent.release_intent_id)
    .bind(dest)
    .fetch_one(db)
    .await?;
    let job = forest_persistence::native_route::dispatch(db, release).await?;
    assert_eq!(job.organisation, "independent");
    let files = state
        .artifact_staging_registry()
        .execution_files(release, artifact, "prod")
        .await?;
    assert!(
        files
            .iter()
            .any(|(path, bytes)| path.ends_with("main.tf") && bytes.contains("backend"))
    );
    Ok(())
}

async fn check_unrelated_pipeline(
    state: &forest_server::State,
    actor: &Actor,
) -> anyhow::Result<()> {
    let db = &state.db;
    let project = Uuid::now_v7();
    let artifact = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO projects (id, organisation,project) VALUES ($1,'understory','ordinary')",
    )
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
