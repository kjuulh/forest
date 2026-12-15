use axum::body::{Body, to_bytes};
use base64::Engine as _;
use forest_grpc_interface::*;
use forest_server::destinations::terraformv1::{TerraformStateStoreState, TerraformV1Server};
use http::{Method, Request, StatusCode};
use tonic::metadata::MetadataValue;
use tower::ServiceExt;

use crate::accepttest::fixtures::{Fixture, fixture, fixture_with_operator_host};

fn authed<T>(token: &str, inner: T) -> tonic::Request<T> {
    let mut req = tonic::Request::new(inner);
    let val: MetadataValue<_> = format!("Bearer {token}").parse().unwrap();
    req.metadata_mut().insert("authorization", val);
    req
}

async fn register_user(f: &Fixture) -> String {
    f.users()
        .register(RegisterRequest {
            username: format!("user-{}", uuid::Uuid::now_v7()),
            email: format!("{}@test.com", uuid::Uuid::now_v7()),
            password: "TestPassword123!".into(),
        })
        .await
        .unwrap()
        .into_inner()
        .tokens
        .unwrap()
        .access_token
}

struct World {
    token: String,
    org: String,
    project: String,
    project_id: String,
    env: String,
}

async fn world(f: &Fixture) -> World {
    let token = register_user(f).await;
    let org = format!("org-{}", uuid::Uuid::now_v7());
    f.organisations()
        .create_organisation(authed(
            &token,
            CreateOrganisationRequest { name: org.clone() },
        ))
        .await
        .unwrap();
    let project = "svc".to_string();
    f.releases()
        .create_project(authed(
            &token,
            CreateProjectRequest {
                organisation: org.clone(),
                project: project.clone(),
            },
        ))
        .await
        .unwrap();
    let env = format!("env-{}", uuid::Uuid::now_v7());
    f.environments()
        .create_environment(authed(
            &token,
            CreateEnvironmentRequest {
                organisation: org.clone(),
                name: env.clone(),
                description: None,
                sort_order: 0,
            },
        ))
        .await
        .unwrap();
    let project_id: uuid::Uuid =
        sqlx::query_scalar("SELECT id FROM projects WHERE organisation = $1 AND project = $2")
            .bind(&org)
            .bind(&project)
            .fetch_one(&f.db)
            .await
            .unwrap();
    World {
        token,
        org,
        project,
        project_id: project_id.to_string(),
        env,
    }
}

async fn terraform_destination(f: &Fixture, w: &World, name: &str) {
    f.destinations()
        .create_destination(authed(
            &w.token,
            CreateDestinationRequest {
                organisation: w.org.clone(),
                name: name.to_string(),
                environment: w.env.clone(),
                metadata: Default::default(),
                r#type: Some(DestinationType {
                    organisation: "forest".into(),
                    name: "terraform".into(),
                    version: 1,
                    description: String::new(),
                    fields: vec![],
                }),
                sensitive_keys: vec![],
            },
        ))
        .await
        .unwrap();
}

fn state_ref(w: &World, destination: &str) -> Option<TerraformStateRef> {
    Some(TerraformStateRef {
        organisation: w.org.clone(),
        project: w.project.clone(),
        environment: w.env.clone(),
        destination: destination.to_string(),
    })
}

async fn backend(
    f: &Fixture,
    method: Method,
    uri: &str,
    password: &str,
    body: &str,
) -> (StatusCode, String) {
    let auth = format!(
        "Basic {}",
        base64::engine::general_purpose::STANDARD.encode(format!("forest-terraform-v1:{password}"))
    );
    let response = TerraformV1Server::router(f.state.clone())
        .oneshot(
            Request::builder()
                .method(method)
                .uri(uri)
                .header(http::header::AUTHORIZATION, auth)
                .header(http::header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

#[tokio::test(flavor = "multi_thread")]
async fn an_admin_gets_a_credential_that_works_against_the_backend() {
    let f = fixture().await.unwrap();
    let w = world(&f).await;
    terraform_destination(&f, &w, "tf-only").await;

    let ro = f
        .terraform_state()
        .issue_terraform_state_credential(authed(
            &w.token,
            IssueTerraformStateCredentialRequest {
                state: state_ref(&w, ""),
                write: false,
                plan: false,
                ttl_seconds: 0,
            },
        ))
        .await
        .unwrap()
        .into_inner();
    assert!(!ro.write && !ro.plan);
    assert_eq!(
        (ro.address, ro.lock_address, ro.unlock_address),
        f.state.terraform_state_store().addresses(&ro.state_id)
    );
    assert!(ro.expires_at_unix > 0);

    let path = format!("/{}", ro.state_id);
    let (status, _) = backend(&f, Method::GET, &path, &ro.password, "").await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "authorised, nothing stored yet"
    );
    let (status, _) = backend(
        &f,
        Method::POST,
        &format!("{path}/lock"),
        &ro.password,
        r#"{"ID":"x"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "read-only cannot lock");

    let rw = f
        .terraform_state()
        .issue_terraform_state_credential(authed(
            &w.token,
            IssueTerraformStateCredentialRequest {
                state: state_ref(&w, ""),
                write: true,
                plan: false,
                ttl_seconds: 60,
            },
        ))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(rw.state_id, ro.state_id);
    let (status, _) = backend(
        &f,
        Method::POST,
        &format!("{path}/lock"),
        &rw.password,
        r#"{"ID":"op"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "read-write can lock");
    f.state
        .terraform_state_store()
        .force_unlock(&rw.state_id)
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn large_state_round_trips_and_oversize_does_not_replace_it() {
    let f = fixture().await.unwrap();
    let w = world(&f).await;
    terraform_destination(&f, &w, "tf-only").await;
    let grant = f
        .terraform_state()
        .issue_terraform_state_credential(authed(
            &w.token,
            IssueTerraformStateCredentialRequest {
                state: state_ref(&w, ""),
                write: true,
                plan: false,
                ttl_seconds: 60,
            },
        ))
        .await
        .unwrap()
        .into_inner();
    let path = format!("/{}", grant.state_id);
    let post = async |suffix: &str, body: &str| {
        let uri = format!("{path}{suffix}");
        backend(&f, Method::POST, &uri, &grant.password, body)
            .await
            .0
    };
    let mut document = String::from(r#"{"version":4,"serial":19}"#);
    document.extend(std::iter::repeat_n(
        ' ',
        forest_models::MAX_TERRAFORM_STATE_BYTES - document.len(),
    ));
    assert_eq!(
        post("/lock", &document).await,
        StatusCode::PAYLOAD_TOO_LARGE
    );
    let lock = r#"{"ID":"large"}"#;
    assert_eq!(post("/lock", lock).await, StatusCode::OK);
    assert_eq!(post("?ID=large", &document).await, StatusCode::OK);
    document.push(' ');
    assert_eq!(
        post("?ID=large", &document).await,
        StatusCode::PAYLOAD_TOO_LARGE
    );
    assert_eq!(post("/unlock", lock).await, StatusCode::OK);
    let restored = f
        .terraform_state()
        .max_decoding_message_size(forest_models::MAX_TERRAFORM_STATE_RESPONSE_BYTES)
        .get_terraform_state(authed(
            &w.token,
            GetTerraformStateRequest {
                state: state_ref(&w, ""),
                version: 0,
            },
        ))
        .await
        .unwrap()
        .into_inner();
    document.pop();
    assert!(restored.content == document, "state bytes changed");
}

#[tokio::test(flavor = "multi_thread")]
async fn only_operator_urls_use_the_private_https_origin() {
    let f = fixture_with_operator_host("https://state.example/");
    let w = world(&f).await;
    terraform_destination(&f, &w, "tf-only").await;
    for (write, plan) in [(false, false), (true, false), (false, true), (true, true)] {
        let issued = f
            .terraform_state()
            .issue_terraform_state_credential(authed(
                &w.token,
                IssueTerraformStateCredentialRequest {
                    state: state_ref(&w, ""),
                    write,
                    plan,
                    ttl_seconds: 0,
                },
            ))
            .await;
        if write && plan {
            assert_eq!(issued.err().unwrap().code(), tonic::Code::InvalidArgument);
            continue;
        }
        let cred = issued.unwrap().into_inner();
        assert_eq!((cred.write, cred.plan), (write, plan));
        let base = format!("https://state.example/{}", cred.state_id);
        assert_eq!(cred.address, base);
        assert_eq!(cred.lock_address, format!("{base}/lock"));
        assert_eq!(cred.unlock_address, format!("{base}/unlock"));
        let (runner, _, _) = f.state.terraform_state_store().addresses(&cred.state_id);
        assert_eq!(
            runner,
            format!(
                "{}/{}",
                f.state.config.terraform_external_host, cred.state_id
            )
        );
        if plan {
            let path = format!("/{}", cred.state_id);
            let lock = r#"{"ID":"plan"}"#;
            let post = |suffix: &str| format!("{path}{suffix}");
            for (suffix, expected) in [
                ("/lock", StatusCode::OK),
                ("?ID=plan", StatusCode::FORBIDDEN),
                ("/unlock", StatusCode::OK),
            ] {
                let (status, _) =
                    backend(&f, Method::POST, &post(suffix), &cred.password, lock).await;
                assert_eq!(status, expected, "{suffix}");
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn another_organisation_cannot_touch_the_state() {
    let f = fixture().await.unwrap();
    let w = world(&f).await;
    terraform_destination(&f, &w, "tf-only").await;
    let outsider = register_user(&f).await;

    let issued = f
        .terraform_state()
        .issue_terraform_state_credential(authed(
            &outsider,
            IssueTerraformStateCredentialRequest {
                state: state_ref(&w, ""),
                write: true,
                plan: false,
                ttl_seconds: 0,
            },
        ))
        .await;
    assert!(issued.is_err(), "outsider must not get a credential");

    let read = f
        .terraform_state()
        .get_terraform_state(authed(
            &outsider,
            GetTerraformStateRequest {
                state: state_ref(&w, ""),
                version: 0,
            },
        ))
        .await;
    assert!(read.is_err());

    let unlock = f
        .terraform_state()
        .force_unlock_terraform_state(authed(
            &outsider,
            ForceUnlockTerraformStateRequest {
                state: state_ref(&w, ""),
            },
        ))
        .await;
    assert!(unlock.is_err());

    let anonymous = f
        .terraform_state()
        .get_terraform_state(tonic::Request::new(GetTerraformStateRequest {
            state: state_ref(&w, ""),
            version: 0,
        }))
        .await;
    assert!(anonymous.is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn versions_are_readable_latest_first_and_by_number() {
    let f = fixture().await.unwrap();
    let w = world(&f).await;
    terraform_destination(&f, &w, "tf-only").await;
    let state_id = forest_server::destinations::terraformv1::TerraformStateStore::legacy_state_id(
        &w.env,
        &w.project_id,
    );
    for serial in [1, 2] {
        sqlx::query("INSERT INTO terraform_states (state_id, content) VALUES ($1, $2)")
            .bind(&state_id)
            .bind(format!(r#"{{"serial":{serial}}}"#))
            .execute(&f.db)
            .await
            .unwrap();
    }

    let listed = f
        .terraform_state()
        .list_terraform_state_versions(authed(
            &w.token,
            ListTerraformStateVersionsRequest {
                state: state_ref(&w, ""),
                limit: 0,
            },
        ))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(listed.state_id, state_id);
    assert_eq!(listed.versions.len(), 2);
    assert!(
        listed.versions[0].version > listed.versions[1].version,
        "newest first"
    );

    let latest = f
        .terraform_state()
        .get_terraform_state(authed(
            &w.token,
            GetTerraformStateRequest {
                state: state_ref(&w, ""),
                version: 0,
            },
        ))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(latest.content, r#"{"serial":2}"#);

    let older = f
        .terraform_state()
        .get_terraform_state(authed(
            &w.token,
            GetTerraformStateRequest {
                state: state_ref(&w, ""),
                version: listed.versions[1].version,
            },
        ))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(older.content, r#"{"serial":1}"#);
}

#[tokio::test(flavor = "multi_thread")]
async fn several_terraform_destinations_need_one_named() {
    let f = fixture().await.unwrap();
    let w = world(&f).await;
    terraform_destination(&f, &w, "tf-a").await;
    terraform_destination(&f, &w, "tf-b").await;
    let legacy = forest_server::destinations::terraformv1::TerraformStateStore::legacy_state_id(
        &w.env,
        &w.project_id,
    );
    sqlx::query(
        "INSERT INTO terraform_state_bindings (state_id, organisation, destination) VALUES ($1, $2, 'tf-a')",
    )
    .bind(&legacy)
    .bind(&w.org)
    .execute(&f.db)
    .await
    .unwrap();

    let versions = async |destination: &str| {
        f.terraform_state()
            .list_terraform_state_versions(authed(
                &w.token,
                ListTerraformStateVersionsRequest {
                    state: state_ref(&w, destination),
                    limit: 0,
                },
            ))
            .await
    };

    let ambiguous = versions("").await.unwrap_err();
    assert_eq!(ambiguous.code(), tonic::Code::FailedPrecondition);
    assert!(
        ambiguous.message().contains("tf-a, tf-b"),
        "{}",
        ambiguous.message()
    );

    assert_eq!(
        versions("tf-a").await.unwrap().into_inner().state_id,
        legacy
    );
    assert_eq!(
        versions("tf-b").await.unwrap().into_inner().state_id,
        forest_server::destinations::terraformv1::TerraformStateStore::destination_state_id(
            &w.env,
            &w.project_id,
            "tf-b"
        )
    );

    let missing = versions("tf-nope").await.unwrap_err();
    assert_eq!(missing.code(), tonic::Code::NotFound);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_legacy_state_is_found_without_naming_a_destination_and_is_not_bound_by_looking() {
    let f = fixture().await.unwrap();
    let w = world(&f).await;
    terraform_destination(&f, &w, "tf-a").await;
    terraform_destination(&f, &w, "tf-b").await;
    let legacy = forest_server::destinations::terraformv1::TerraformStateStore::legacy_state_id(
        &w.env,
        &w.project_id,
    );
    sqlx::query("INSERT INTO terraform_states (state_id, content) VALUES ($1, '{}')")
        .bind(&legacy)
        .execute(&f.db)
        .await
        .unwrap();

    let listed = f
        .terraform_state()
        .list_terraform_state_versions(authed(
            &w.token,
            ListTerraformStateVersionsRequest {
                state: state_ref(&w, ""),
                limit: 0,
            },
        ))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(listed.state_id, legacy);

    let bound: Option<String> =
        sqlx::query_scalar("SELECT destination FROM terraform_state_bindings WHERE state_id = $1")
            .bind(&legacy)
            .fetch_optional(&f.db)
            .await
            .unwrap();
    assert_eq!(bound, None, "an operator reading must not choose the owner");
}

#[tokio::test(flavor = "multi_thread")]
async fn force_unlock_reports_what_it_removed() {
    let f = fixture().await.unwrap();
    let w = world(&f).await;
    terraform_destination(&f, &w, "tf-only").await;
    let state_id = forest_server::destinations::terraformv1::TerraformStateStore::legacy_state_id(
        &w.env,
        &w.project_id,
    );
    let owner = uuid::Uuid::new_v4();
    sqlx::query(
        "INSERT INTO terraform_state_locks
             (state_id, lock_id, operation, who, principal, release_id, replica)
         VALUES ($1, 'crashed-apply', 'OperationTypeApply', 'root@task', $2, $3, 'replica-a')",
    )
    .bind(&state_id)
    .bind(format!("release:{owner}@replica-a:org/dest"))
    .bind(owner)
    .execute(&f.db)
    .await
    .unwrap();

    let listed = f
        .terraform_state()
        .list_terraform_state_versions(authed(
            &w.token,
            ListTerraformStateVersionsRequest {
                state: state_ref(&w, ""),
                limit: 0,
            },
        ))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(listed.lock_id, "crashed-apply");
    let lock = listed.lock.expect("versions reports who holds the lock");
    assert_eq!(lock.lock_id, "crashed-apply");
    assert_eq!(lock.operation, "OperationTypeApply");
    assert_eq!(lock.who, "root@task");
    assert_eq!(lock.release_id, owner.to_string());
    assert_eq!(lock.holder, format!("forest release {owner} on replica-a"));
    assert_eq!(
        lock.release_status, "",
        "the owning release is not on record"
    );

    let unlocked = f
        .terraform_state()
        .force_unlock_terraform_state(authed(
            &w.token,
            ForceUnlockTerraformStateRequest {
                state: state_ref(&w, ""),
            },
        ))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(unlocked.removed_lock_id, "crashed-apply");
    sqlx::query(
        "INSERT INTO terraform_state_locks(state_id,lock_id,operation)
                 VALUES($1,'cleanup-pending','native-preview')",
    )
    .bind(&state_id)
    .execute(&f.db)
    .await
    .unwrap();
    let pending = f
        .terraform_state()
        .force_unlock_terraform_state(authed(
            &w.token,
            ForceUnlockTerraformStateRequest {
                state: state_ref(&w, ""),
            },
        ))
        .await
        .unwrap_err();
    assert_eq!(pending.code(), tonic::Code::FailedPrecondition);
    assert!(pending.message().starts_with("intake_teardown_pending:"));
}

#[tokio::test(flavor = "multi_thread")]
async fn recovery_releases_only_the_terminal_native_preview_at_the_expected_head()
-> anyhow::Result<()> {
    use uuid::Uuid;

    let f = fixture().await?;
    let w = world(&f).await;
    let other = world(&f).await;
    let destination = "tf-recovery";
    terraform_destination(&f, &w, destination).await;
    let state_id = format!("{}.{}", w.env, w.project_id);
    let intent = Uuid::now_v7();
    let release = Uuid::now_v7();
    let lock = Uuid::now_v7();
    let job = format!("{release}/1");
    let owner = format!("job:{job}@2");

    let head: i64 = sqlx::query_scalar(
        "WITH bound AS (
            INSERT INTO terraform_state_bindings(state_id,organisation,destination)
            VALUES ($1,$2,$3)
        ), i AS (
            INSERT INTO release_intents(id,artifact,annotation_id,project_id,stages,status,next_evaluate_at)
            VALUES ($4,gen_random_uuid(),gen_random_uuid(),$5,'{\"plan\":{\"native_intake\":\"reviewed\"}}',
                    'ACTIVE',clock_timestamp()+interval '1 hour') RETURNING *
        ), r AS (
            INSERT INTO release_states(release_id,release_intent_id,project_id,destination_id,artifact_id,status,mode,stage_id)
            SELECT $6,i.id,i.project_id,d.id,i.artifact,'FAILED','plan','plan' FROM i
            JOIN destinations d ON d.organisation=$2 AND d.name=$3 RETURNING *
        ), j AS (
            INSERT INTO release_jobs(id,organisation,release_state_id,attempt,destination_id,kind,state,fence,leased_until,stream_version)
            SELECT $7,$2,r.release_id,1,r.destination_id,'plan','claimed',2,clock_timestamp()-interval '1 hour',2 FROM r
        ), l AS (
            INSERT INTO terraform_state_locks(state_id,lock_id,operation,principal,release_id)
            SELECT $1,$8,'native-preview',$9,release_id FROM r
        )
        INSERT INTO terraform_states(state_id,content) VALUES ($1,'{\"serial\":42}') RETURNING id",
    )
    .bind(&state_id)
    .bind(&w.org)
    .bind(destination)
    .bind(intent)
    .bind(w.project_id.parse::<Uuid>()?)
    .bind(release)
    .bind(&job)
    .bind(lock.to_string())
    .bind(&owner)
    .fetch_one(&f.db)
    .await?;

    let request = ReleaseNativePreviewLockRequest {
        state: state_ref(&w, destination),
        release_intent_id: intent.to_string(),
        lock_id: lock.to_string(),
        expected_head_version: head,
        teardown_confirmed: true,
    };
    let recover = |token: &str, request| {
        let mut client = f.terraform_state();
        let request = authed(token, request);
        async move { client.release_native_preview_lock(request).await }
    };
    assert_eq!(
        recover(&other.token, request.clone())
            .await
            .unwrap_err()
            .code(),
        tonic::Code::PermissionDenied
    );
    let refused = |status: tonic::Status, reason| {
        assert_eq!(status.code(), tonic::Code::FailedPrecondition);
        assert_eq!(status.message(), reason);
    };
    let owner_refusal = "native_preview_lock_not_owned_by_terminal_intent";
    refused(
        recover(&w.token, request.clone()).await.unwrap_err(),
        owner_refusal,
    );

    sqlx::query("UPDATE release_intents SET status='FAILED' WHERE id=$1")
        .bind(intent)
        .execute(&f.db)
        .await?;
    // An expired lease is not terminal until Forest commits its timeout.
    refused(
        recover(&w.token, request.clone()).await.unwrap_err(),
        owner_refusal,
    );
    sqlx::query("UPDATE release_jobs SET state='interrupted' WHERE id=$1")
        .bind(&job)
        .execute(&f.db)
        .await?;

    for wrong in [
        ReleaseNativePreviewLockRequest {
            release_intent_id: Uuid::now_v7().to_string(),
            ..request.clone()
        },
        ReleaseNativePreviewLockRequest {
            lock_id: Uuid::now_v7().to_string(),
            ..request.clone()
        },
    ] {
        refused(recover(&w.token, wrong).await.unwrap_err(), owner_refusal);
    }
    sqlx::query("UPDATE release_jobs SET fence=3 WHERE id=$1")
        .bind(&job)
        .execute(&f.db)
        .await?;
    refused(
        recover(&w.token, request.clone()).await.unwrap_err(),
        owner_refusal,
    );
    sqlx::query("UPDATE release_jobs SET fence=2 WHERE id=$1")
        .bind(&job)
        .execute(&f.db)
        .await?;

    refused(
        recover(
            &w.token,
            ReleaseNativePreviewLockRequest {
                teardown_confirmed: false,
                ..request.clone()
            },
        )
        .await
        .unwrap_err(),
        "intake_teardown_unconfirmed",
    );
    refused(
        recover(
            &w.token,
            ReleaseNativePreviewLockRequest {
                expected_head_version: head + 1,
                ..request.clone()
            },
        )
        .await
        .unwrap_err(),
        "native_preview_head_changed",
    );
    sqlx::query("UPDATE release_states SET status='RUNNING' WHERE release_id=$1")
        .bind(release)
        .execute(&f.db)
        .await?;
    refused(
        recover(&w.token, request.clone()).await.unwrap_err(),
        owner_refusal,
    );
    sqlx::query("UPDATE release_states SET status='FAILED' WHERE release_id=$1")
        .bind(release)
        .execute(&f.db)
        .await?;

    let mut holding = f.db.begin().await?;
    sqlx::query("SELECT 1 FROM terraform_state_locks WHERE state_id=$1 FOR UPDATE")
        .bind(&state_id)
        .fetch_one(&mut *holding)
        .await?;
    let busy = recover(&w.token, request.clone()).await.unwrap_err();
    assert_eq!(busy.code(), tonic::Code::Aborted);
    assert_eq!(busy.message(), "native_preview_recovery_busy");
    holding.rollback().await?;

    let (a, b) = tokio::join!(
        recover(&w.token, request.clone()),
        recover(&w.token, request)
    );
    let (released, duplicate) = if a.is_ok() { (a?, b) } else { (b?, a) };
    assert_eq!(released.into_inner().removed_lock_id, lock.to_string());
    refused(duplicate.unwrap_err(), owner_refusal);

    let versions = f
        .terraform_state()
        .list_terraform_state_versions(authed(
            &w.token,
            ListTerraformStateVersionsRequest {
                state: state_ref(&w, destination),
                limit: 0,
            },
        ))
        .await?
        .into_inner();
    assert!(versions.lock.is_none() && versions.lock_id.is_empty());
    assert_eq!(versions.versions.len(), 1);
    assert_eq!(versions.versions[0].version, head);
    let latest = f
        .terraform_state()
        .get_terraform_state(authed(
            &w.token,
            GetTerraformStateRequest {
                state: state_ref(&w, destination),
                version: 0,
            },
        ))
        .await?
        .into_inner();
    assert_eq!(latest.content, "{\"serial\":42}");

    let audit = sqlx::query_scalar::<_, serde_json::Value>(
        "SELECT metadata FROM org_events WHERE organisation=$1 AND resource_id=$2
         AND action='native_preview_lock_released'",
    )
    .bind(&w.org)
    .bind(&state_id)
    .fetch_all(&f.db)
    .await?;
    assert_eq!(audit.len(), 1);
    assert_eq!(audit[0]["release_intent_id"], intent.to_string());
    assert_eq!(audit[0]["owner"], owner);
    assert_eq!(audit[0]["head_version"], head.to_string());
    assert!(audit[0]["actor"].as_str().unwrap().starts_with("user:"));
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_member_who_is_not_an_admin_is_refused_every_call() {
    let f = fixture().await.unwrap();
    let w = world(&f).await;
    terraform_destination(&f, &w, "tf-only").await;

    let member = f
        .users()
        .register(RegisterRequest {
            username: format!("member-{}", uuid::Uuid::now_v7()),
            email: format!("{}@test.com", uuid::Uuid::now_v7()),
            password: "TestPassword123!".into(),
        })
        .await
        .unwrap()
        .into_inner();
    let member_token = member.tokens.unwrap().access_token;
    let org_id: uuid::Uuid = sqlx::query_scalar("SELECT id FROM organisations WHERE name = $1")
        .bind(&w.org)
        .fetch_one(&f.db)
        .await
        .unwrap();
    f.organisations()
        .add_member(authed(
            &w.token,
            AddMemberRequest {
                organisation_id: org_id.to_string(),
                user_id: member.user.unwrap().user_id,
                role: "member".into(),
            },
        ))
        .await
        .unwrap();

    let mut client = f.terraform_state();
    let denied = |r: Result<(), tonic::Status>, what: &str| {
        let status = r.expect_err(what);
        assert_eq!(status.code(), tonic::Code::PermissionDenied, "{what}");
        assert!(
            status.message().contains("admin"),
            "{what}: {}",
            status.message()
        );
    };

    for (write, plan) in [(false, false), (false, true), (true, false)] {
        denied(
            client
                .issue_terraform_state_credential(authed(
                    &member_token,
                    IssueTerraformStateCredentialRequest {
                        state: state_ref(&w, ""),
                        write,
                        plan,
                        ttl_seconds: 0,
                    },
                ))
                .await
                .map(|_| ()),
            "credential",
        );
    }
    denied(
        client
            .get_terraform_state(authed(
                &member_token,
                GetTerraformStateRequest {
                    state: state_ref(&w, ""),
                    version: 0,
                },
            ))
            .await
            .map(|_| ()),
        "pull",
    );
    denied(
        client
            .list_terraform_state_versions(authed(
                &member_token,
                ListTerraformStateVersionsRequest {
                    state: state_ref(&w, ""),
                    limit: 0,
                },
            ))
            .await
            .map(|_| ()),
        "versions",
    );
    denied(
        client
            .force_unlock_terraform_state(authed(
                &member_token,
                ForceUnlockTerraformStateRequest {
                    state: state_ref(&w, ""),
                },
            ))
            .await
            .map(|_| ()),
        "unlock",
    );
    denied(
        client
            .release_native_preview_lock(authed(
                &member_token,
                ReleaseNativePreviewLockRequest {
                    state: state_ref(&w, "tf-only"),
                    release_intent_id: uuid::Uuid::now_v7().to_string(),
                    lock_id: uuid::Uuid::now_v7().to_string(),
                    expected_head_version: 1,
                    teardown_confirmed: true,
                },
            ))
            .await
            .map(|_| ()),
        "recover a native preview lock",
    );
}
