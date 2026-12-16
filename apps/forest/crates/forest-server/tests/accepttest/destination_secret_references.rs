use std::collections::HashMap;
use std::time::Duration;

use forest_grpc_interface::runner_service_client::RunnerServiceClient;
use forest_grpc_interface::secret_service_client::SecretServiceClient;
use forest_grpc_interface::*;
use tonic::metadata::MetadataValue;

use crate::accepttest::fixtures::{Fixture, RUNNER_TOKEN, fixture, restricted_fixture};

const VALUE: &str = "fake-forest-token-0123456789abcdef";

fn authed<T>(token: &str, inner: T) -> tonic::Request<T> {
    let mut req = tonic::Request::new(inner);
    let val: MetadataValue<_> = format!("Bearer {token}").parse().expect("valid metadata");
    req.metadata_mut().insert("authorization", val);
    req
}

struct Org {
    fx: Fixture,
    name: String,
    environment: String,
    admin: String,
    member: String,
}

async fn register(fx: &Fixture) -> (String, String) {
    let r = fx
        .users()
        .register(RegisterRequest {
            username: format!("secretref-{}", uuid::Uuid::now_v7()),
            email: format!("{}@test.com", uuid::Uuid::now_v7()),
            password: "TestPassword123!".into(),
        })
        .await
        .expect("register")
        .into_inner();
    (r.tokens.unwrap().access_token, r.user.unwrap().user_id)
}

async fn an_org() -> Org {
    let fx = fixture().await.unwrap();
    let (admin, _) = register(&fx).await;
    let (member, member_id) = register(&fx).await;
    let suffix = uuid::Uuid::now_v7();
    let name = format!("secretref-org-{suffix}");
    let environment = format!("secretref-env-{suffix}");
    fx.organisations()
        .create_organisation(authed(
            &admin,
            CreateOrganisationRequest { name: name.clone() },
        ))
        .await
        .expect("create org");
    let org_id: uuid::Uuid = sqlx::query_scalar("SELECT id FROM organisations WHERE name = $1")
        .bind(&name)
        .fetch_one(&fx.db)
        .await
        .unwrap();
    fx.organisations()
        .add_member(authed(
            &admin,
            AddMemberRequest {
                organisation_id: org_id.to_string(),
                user_id: member_id,
                role: "member".into(),
            },
        ))
        .await
        .expect("add member");
    fx.environments()
        .create_environment(authed(
            &admin,
            CreateEnvironmentRequest {
                organisation: name.clone(),
                name: environment.clone(),
                description: None,
                sort_order: 0,
            },
        ))
        .await
        .expect("create environment");
    Org {
        fx,
        name,
        environment,
        admin,
        member,
    }
}

fn terraform_type() -> DestinationType {
    DestinationType {
        organisation: "forest".into(),
        name: "terraform".into(),
        version: 1,
        description: String::new(),
        fields: vec![],
    }
}

const ROOT: &str = r#"
terraform {
  backend "http" {}
}

variable "forest_token" {
  type = string
}

variable "out_path" {
  type = string
}

resource "terraform_data" "use" {
  provisioner "local-exec" {
    command     = "printf '%s' \"$TOKEN\" > \"$OUT\"; echo \"token is $TOKEN\""
    environment = {
      TOKEN = var.forest_token
      OUT   = var.out_path
    }
  }
}
"#;

impl Org {
    async fn set_secret(&self, name: &str, value: &str) {
        SecretServiceClient::new(self.fx.channel.clone())
            .set_secret(authed(
                &self.admin,
                SetSecretRequest {
                    organisation: self.name.clone(),
                    name: name.into(),
                    value: value.into(),
                    ..Default::default()
                },
            ))
            .await
            .expect("set secret");
    }

    async fn create_destination(
        &self,
        name: &str,
        destination_type: DestinationType,
        metadata: HashMap<String, String>,
        sensitive_keys: Vec<String>,
    ) -> tonic::Result<()> {
        self.fx
            .destinations()
            .create_destination(authed(
                &self.admin,
                CreateDestinationRequest {
                    organisation: self.name.clone(),
                    name: name.into(),
                    environment: self.environment.clone(),
                    metadata,
                    r#type: Some(destination_type),
                    sensitive_keys,
                },
            ))
            .await
            .map(|_| ())
    }

    async fn destination(&self, name: &str) -> Destination {
        self.fx
            .destinations()
            .get_destinations(authed(
                &self.member,
                GetDestinationsRequest {
                    organisation: self.name.clone(),
                },
            ))
            .await
            .expect("get destinations")
            .into_inner()
            .destinations
            .into_iter()
            .find(|d| d.name == name)
            .expect("destination listed")
    }

    async fn upload(&self, files: Vec<(String, String, String)>) -> String {
        let mut client = self.fx.artifacts();
        let upload_id = client
            .begin_upload_artifact(authed(&self.admin, BeginUploadArtifactRequest {}))
            .await
            .expect("begin upload")
            .into_inner()
            .upload_id;
        let uploads: Vec<UploadArtifactRequest> = files
            .into_iter()
            .map(
                |(destination, file_name, file_content)| UploadArtifactRequest {
                    upload_id: upload_id.clone(),
                    file_name,
                    file_content,
                    env: self.environment.clone(),
                    destination,
                    category: "deployment".into(),
                },
            )
            .collect();
        client
            .upload_artifact(authed(&self.admin, tokio_stream::iter(uploads)))
            .await
            .expect("upload artifact");
        let artifact_id = client
            .commit_artifact(authed(&self.admin, CommitArtifactRequest { upload_id }))
            .await
            .expect("commit artifact")
            .into_inner()
            .artifact_id;

        self.fx
            .releases()
            .annotate_release(authed(
                &self.admin,
                AnnotateReleaseRequest {
                    artifact_id: artifact_id.clone(),
                    project: Some(Project {
                        organisation: self.name.clone(),
                        project: "secret-refs".into(),
                        readme: String::new(),
                        description: String::new(),
                        metadata: Some(Default::default()),
                    }),
                    metadata: HashMap::new(),
                    source: Some(Source {
                        user: Some("test-user".into()),
                        email: Some("test@example.com".into()),
                        user_id: None,
                        source_type: Some("ci".into()),
                        run_url: None,
                    }),
                    context: Some(ArtifactContext {
                        title: "secret references".into(),
                        description: None,
                        web: None,
                        pr: None,
                    }),
                    r#ref: Some(Ref {
                        commit_sha: "abc123".into(),
                        branch: Some("main".into()),
                        commit_message: None,
                        version: None,
                        repo_url: None,
                    }),
                    annotation_only: false,
                },
            ))
            .await
            .expect("annotate release");
        artifact_id
    }

    async fn release(&self, artifact_id: &str, destination: &str) -> uuid::Uuid {
        let intents = self
            .fx
            .releases()
            .release(authed(
                &self.admin,
                ReleaseRequest {
                    artifact_id: artifact_id.into(),
                    destinations: vec![destination.into()],
                    environments: vec![],
                    force: false,
                    use_pipeline: false,
                    prepare_only: false,
                },
            ))
            .await
            .expect("release")
            .into_inner()
            .intents;
        intents[0].release_intent_id.parse().unwrap()
    }

    async fn wait_terminal(&self, intent: uuid::Uuid) -> (String, Option<String>) {
        for _ in 0..240 {
            let row: Option<(String, Option<String>)> = sqlx::query_as(
                "SELECT status, error_message FROM release_states WHERE release_intent_id = $1",
            )
            .bind(intent)
            .fetch_optional(&self.fx.db)
            .await
            .unwrap();
            if let Some((status, error)) = row
                && matches!(
                    status.as_str(),
                    "SUCCEEDED" | "FAILED" | "CANCELLED" | "TIMED_OUT"
                )
            {
                return (status, error);
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        panic!("release {intent} did not finish");
    }

    async fn logs(&self, intent: uuid::Uuid) -> String {
        let blocks: Vec<String> = sqlx::query_scalar(
            "SELECT log_lines::text FROM release_logs WHERE release_intent_id = $1 ORDER BY sequence",
        )
        .bind(intent)
        .fetch_all(&self.fx.db)
        .await
        .unwrap();
        blocks.join("\n")
    }

    async fn logs_containing(&self, intent: uuid::Uuid, needle: &str) -> String {
        for _ in 0..40 {
            let logs = self.logs(intent).await;
            if logs.contains(needle) {
                return logs;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        let logs = self.logs(intent).await;
        panic!("release logs never contained {needle:?}:\n{logs}");
    }

    async fn states(&self) -> Vec<String> {
        sqlx::query_scalar("SELECT content FROM terraform_states WHERE state_id LIKE $1")
            .bind(format!("{}.%", self.environment))
            .fetch_all(&self.fx.db)
            .await
            .unwrap()
    }

    async fn resolves(&self) -> Vec<serde_json::Value> {
        sqlx::query_scalar(
            "SELECT metadata FROM org_events
             WHERE organisation = $1 AND resource_type = 'secret' AND action = 'resolved'
             ORDER BY sequence",
        )
        .bind(&self.name)
        .fetch_all(&self.fx.db)
        .await
        .unwrap()
    }

    async fn terraform_destination(&self, name: &str, out: &std::path::Path) {
        self.create_destination(
            name,
            terraform_type(),
            HashMap::from([
                (
                    "forest_token".to_string(),
                    format!("secret://{}/forest-runs-token", self.name),
                ),
                ("out_path".to_string(), out.display().to_string()),
            ]),
            vec![],
        )
        .await
        .expect("create terraform destination");
    }

    async fn terraform_release(&self, destination: &str) -> uuid::Uuid {
        let artifact = self
            .upload(vec![(
                destination.to_string(),
                format!(
                    "{}/{destination}/forest/terraform@1/main.tf",
                    self.environment
                ),
                ROOT.to_string(),
            )])
            .await;
        self.release(&artifact, destination).await
    }
}

fn require_terraform() {
    let found = ["tofu", "terraform"].iter().any(|exe| {
        std::process::Command::new(exe)
            .arg("version")
            .output()
            .is_ok_and(|o| o.status.success())
    });
    assert!(
        found,
        "this test needs `tofu` or `terraform` on PATH (CI installs OpenTofu 1.12.6)"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_terraform_run_gets_the_secret_without_it_reaching_state_or_logs() {
    require_terraform();
    let org = an_org().await;
    org.set_secret("forest-runs-token", VALUE).await;
    let out = tempfile::tempdir().unwrap();
    let out_file = out.path().join("token.txt");
    org.terraform_destination("tf-refs", &out_file).await;

    let intent = org.terraform_release("tf-refs").await;
    let (status, error) = org.wait_terminal(intent).await;
    let logs = org.logs_containing(intent, "token is ***").await;
    assert_eq!(status, "SUCCEEDED", "{error:?}\n{logs}");

    assert_eq!(
        std::fs::read_to_string(&out_file).expect("terraform wrote the token"),
        VALUE,
        "Terraform received the resolved value as TF_VAR_forest_token"
    );
    assert!(
        !logs.contains(VALUE),
        "release logs leak the value:\n{logs}"
    );
    assert!(
        logs.contains(&format!(
            "forest_token = secret://{}/forest-runs-token (version 1)",
            org.name
        )),
        "{logs}"
    );

    let states = org.states().await;
    assert!(!states.is_empty(), "the run kept its state in Forest");
    for state in &states {
        assert!(!state.contains(VALUE), "terraform state leaks the value");
    }

    let resolves = org.resolves().await;
    assert_eq!(resolves.len(), 1, "{resolves:?}");
    let purpose = resolves[0]["purpose"].as_str().unwrap();
    assert!(
        purpose.starts_with("release:") && purpose.ends_with("/destination:tf-refs"),
        "{purpose}"
    );
    assert_eq!(resolves[0]["name"], "forest-runs-token");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_missing_secret_fails_the_release_before_terraform_starts() {
    let org = an_org().await;
    let out = tempfile::tempdir().unwrap();
    let out_file = out.path().join("token.txt");
    org.terraform_destination("tf-missing", &out_file).await;

    let intent = org.terraform_release("tf-missing").await;
    let (status, error) = org.wait_terminal(intent).await;

    assert_eq!(status, "FAILED");
    let error = error.expect("an error message");
    assert!(error.contains("forest-runs-token"), "{error}");
    assert!(error.contains("does not exist"), "{error}");
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let logs = org.logs(intent).await;
    assert!(
        !logs.contains("Initializing"),
        "terraform init ran despite the missing secret:\n{logs}"
    );
    assert!(!out_file.exists());
    assert!(org.states().await.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_reference_into_another_organisation_is_refused() {
    let org = an_org().await;
    let err = org
        .create_destination(
            "cross-org",
            terraform_type(),
            HashMap::from([(
                "forest_token".to_string(),
                "secret://someone-else/forest-runs-token".to_string(),
            )]),
            vec![],
        )
        .await
        .expect_err("a reference into another organisation must not be saved");
    assert_eq!(err.code(), tonic::Code::InvalidArgument, "{err:?}");
    assert!(err.message().contains("another organisation"), "{err:?}");

    let err = org
        .create_destination(
            "malformed",
            terraform_type(),
            HashMap::from([("forest_token".to_string(), "secret://".to_string())]),
            vec![],
        )
        .await
        .expect_err("a malformed reference must not be saved");
    assert_eq!(err.code(), tonic::Code::InvalidArgument, "{err:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_runner_receives_the_resolved_value_and_the_keys_to_mask() {
    let org = an_org().await;
    org.set_secret("runner-token", VALUE).await;
    org.create_destination(
        "runner-refs",
        DestinationType {
            organisation: "forage".into(),
            name: "containers".into(),
            version: 1,
            description: String::new(),
            fields: vec![],
        },
        HashMap::from([
            (
                "forage_url".to_string(),
                "http://forage.invalid".to_string(),
            ),
            ("namespace".to_string(), "ns".to_string()),
            (
                "token".to_string(),
                format!("secret://{}/runner-token", org.name),
            ),
        ]),
        vec![],
    )
    .await
    .expect("create forage destination");

    let restricted = restricted_fixture().await.unwrap();
    let (work_tx, mut work_rx) = tokio::sync::mpsc::channel::<WorkAssignment>(8);
    let mut keep_open = Vec::new();
    for channel in [org.fx.channel.clone(), restricted.channel.clone()] {
        let (tx, rx) = tokio::sync::mpsc::channel(4);
        tx.send(RunnerMessage {
            message: Some(runner_message::Message::Register(RunnerRegister {
                runner_id: format!("secretref-runner-{}", uuid::Uuid::now_v7()),
                capabilities: vec![DestinationCapability {
                    organisation: "forage".into(),
                    name: "containers".into(),
                    version: 1,
                }],
                max_concurrent: 1,
            })),
        })
        .await
        .unwrap();
        keep_open.push(tx);
        let mut inbound = RunnerServiceClient::new(channel)
            .register_runner(authed(
                RUNNER_TOKEN,
                tokio_stream::wrappers::ReceiverStream::new(rx),
            ))
            .await
            .expect("register runner")
            .into_inner();
        let ack = inbound.message().await.unwrap().unwrap();
        assert!(matches!(
            ack.message,
            Some(server_message::Message::RegisterAck(_))
        ));
        let work_tx = work_tx.clone();
        tokio::spawn(async move {
            while let Ok(Some(msg)) = inbound.message().await {
                if let Some(server_message::Message::WorkAssignment(work)) = msg.message {
                    let _ = work_tx.send(work).await;
                }
            }
        });
    }

    let artifact = org
        .upload(vec![(
            "runner-refs".into(),
            "deployment.yaml".into(),
            "kind: ConfigMap\n".into(),
        )])
        .await;
    let mut assignment = None;
    for _ in 0..5 {
        org.release(&artifact, "runner-refs").await;
        if let Ok(Some(work)) = tokio::time::timeout(Duration::from_secs(10), work_rx.recv()).await
        {
            assignment = Some(work);
            break;
        }
    }
    let assignment = assignment.expect(
        "the runner is given the release (other tests' in-process schedulers may take a try)",
    );

    let destination = assignment.destination.clone().unwrap();
    assert_eq!(destination.metadata["token"], VALUE);
    assert_eq!(destination.masked_keys, vec!["token".to_string()]);
    assert_eq!(destination.metadata["namespace"], "ns");

    RunnerServiceClient::new(org.fx.channel.clone())
        .complete_release(authed(
            RUNNER_TOKEN,
            CompleteReleaseRequest {
                release_token: assignment.release_token.clone(),
                outcome: ReleaseOutcome::Failure as i32,
                error_message: "acceptance test cleanup".into(),
                plan_output: None,
            },
        ))
        .await
        .expect("complete the release");
    drop(keep_open);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_admin_moves_a_sensitive_value_into_a_secret_without_it_leaving_the_server() {
    let org = an_org().await;
    org.create_destination(
        "move-me",
        terraform_type(),
        HashMap::from([
            ("forest_token".to_string(), VALUE.to_string()),
            ("region".to_string(), "eu-west-1".to_string()),
        ]),
        vec!["forest_token".into()],
    )
    .await
    .expect("create destination");
    assert!(
        !org.destination("move-me")
            .await
            .metadata
            .contains_key("forest_token")
    );

    let request = |token: &str| {
        authed(
            token,
            MoveDestinationMetadataToSecretRequest {
                organisation: org.name.clone(),
                name: "move-me".into(),
                key: "forest_token".into(),
                secret: "moved-token".into(),
                overwrite: false,
            },
        )
    };

    let err = org
        .fx
        .destinations()
        .move_destination_metadata_to_secret(request(&org.member))
        .await
        .expect_err("a member cannot create secrets");
    assert_eq!(err.code(), tonic::Code::PermissionDenied, "{err:?}");

    let moved = org
        .fx
        .destinations()
        .move_destination_metadata_to_secret(request(&org.admin))
        .await
        .expect("an admin moves the value")
        .into_inner();
    let reference = format!("secret://{}/moved-token", org.name);
    assert_eq!(moved.reference, reference);
    assert_eq!(moved.secret_version, 1);
    assert!(!format!("{moved:?}").contains(VALUE));

    let listed = org.destination("move-me").await;
    assert_eq!(listed.metadata["forest_token"], reference);
    assert_eq!(listed.metadata["region"], "eu-west-1");
    assert!(listed.sensitive_keys.is_empty(), "{listed:?}");

    let secrets = SecretServiceClient::new(org.fx.channel.clone())
        .list_secrets(authed(
            &org.member,
            ListSecretsRequest {
                organisation: org.name.clone(),
            },
        ))
        .await
        .unwrap()
        .into_inner()
        .secrets;
    assert_eq!(secrets.len(), 1);
    assert_eq!(secrets[0].name, "moved-token");

    let err = org
        .fx
        .destinations()
        .move_destination_metadata_to_secret(request(&org.admin))
        .await
        .expect_err("a reference cannot be moved again");
    assert_eq!(err.code(), tonic::Code::FailedPrecondition, "{err:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn moving_into_an_existing_secret_is_refused_unless_overwrite_is_set() {
    let org = an_org().await;
    org.set_secret("live-token", "the-live-value-must-survive")
        .await;
    org.create_destination(
        "move-clash",
        terraform_type(),
        HashMap::from([("forest_token".to_string(), VALUE.to_string())]),
        vec!["forest_token".into()],
    )
    .await
    .expect("create destination");

    let request = |overwrite: bool| {
        authed(
            &org.admin,
            MoveDestinationMetadataToSecretRequest {
                organisation: org.name.clone(),
                name: "move-clash".into(),
                key: "forest_token".into(),
                secret: "live-token".into(),
                overwrite,
            },
        )
    };

    let err = org
        .fx
        .destinations()
        .move_destination_metadata_to_secret(request(false))
        .await
        .expect_err("an existing secret must not be replaced silently");
    assert_eq!(err.code(), tonic::Code::FailedPrecondition, "{err:?}");
    assert!(err.message().contains("already exists"), "{err:?}");

    let listed = org.destination("move-clash").await;
    assert!(
        !listed.metadata.contains_key("forest_token"),
        "the destination still holds its own hidden value: {listed:?}"
    );
    let version: i64 = sqlx::query_scalar(
        "SELECT version FROM org_secrets WHERE organisation = $1 AND name = 'live-token'",
    )
    .bind(&org.name)
    .fetch_one(&org.fx.db)
    .await
    .unwrap();
    assert_eq!(version, 1, "the live secret was not touched");

    let moved = org
        .fx
        .destinations()
        .move_destination_metadata_to_secret(request(true))
        .await
        .expect("overwrite replaces the secret")
        .into_inner();
    assert_eq!(moved.secret_version, 2);
    assert_eq!(
        org.destination("move-clash").await.metadata["forest_token"],
        format!("secret://{}/live-token", org.name)
    );
}

impl Org {
    async fn set_policy(&self, name: &str, selectors: &[&str]) {
        SecretServiceClient::new(self.fx.channel.clone())
            .update_secret(authed(
                &self.admin,
                UpdateSecretRequest {
                    organisation: self.name.clone(),
                    name: name.into(),
                    use_policy: Some(SecretUsePolicy {
                        selectors: selectors.iter().map(|s| s.to_string()).collect(),
                    }),
                    ..Default::default()
                },
            ))
            .await
            .expect("set policy");
    }

    async fn denials(&self) -> Vec<serde_json::Value> {
        sqlx::query_scalar(
            "SELECT metadata FROM org_events
             WHERE organisation = $1 AND resource_type = 'secret' AND action = 'denied'
             ORDER BY sequence",
        )
        .bind(&self.name)
        .fetch_all(&self.fx.db)
        .await
        .unwrap()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn preview_rejects_an_ordinary_reference_before_resolving_it() {
    let org = an_org().await;
    org.set_secret("region", "eu-west-1").await;
    org.create_destination(
        "tf-preview",
        terraform_type(),
        HashMap::from([
            ("forest_native_preview".into(), "required".into()),
            ("aws_region".into(), format!("secret://{}/region", org.name)),
        ]),
        vec![],
    )
    .await
    .unwrap();

    let intent = org.terraform_release("tf-preview").await;
    let (status, error) = org.wait_terminal(intent).await;
    assert_eq!(status, "FAILED");
    assert!(error.unwrap().contains("native preview metadata"));
    assert!(org.resolves().await.is_empty());
    assert!(org.denials().await.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn the_preview_key_on_a_non_terraform_destination_stops_dispatch_before_resolution() {
    let org = an_org().await;
    org.set_secret("region", "eu-west-1").await;
    org.create_destination(
        "noop-preview",
        DestinationType {
            organisation: "forest".into(),
            name: "noop".into(),
            version: 1,
            ..Default::default()
        },
        HashMap::from([
            ("forest_native_preview".into(), "required".into()),
            ("region".into(), format!("secret://{}/region", org.name)),
        ]),
        vec![],
    )
    .await
    .unwrap();

    let artifact = org
        .upload(vec![(
            "noop-preview".into(),
            "deployment.yaml".into(),
            "kind: ConfigMap\n".into(),
        )])
        .await;
    let intent = org.release(&artifact, "noop-preview").await;
    let (status, error) = org.wait_terminal(intent).await;
    assert_eq!(status, "FAILED", "{error:?}");
    assert!(
        error
            .unwrap()
            .contains("invalid native preview destination")
    );
    assert!(org.resolves().await.is_empty());
    assert!(org.denials().await.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_legacy_name_with_a_matching_policy_can_supply_a_terraform_input() {
    require_terraform();
    let org = an_org().await;
    let name = "forest-iac-data-dev-plan";
    let out = tempfile::tempdir().unwrap();
    let out_file = out.path().join("token.txt");
    org.set_secret(
        name,
        r#"{"access_key_id":"test","secret_access_key":"sample"}"#,
    )
    .await;
    org.set_policy(name, &["destination:data-dev"]).await;
    org.create_destination(
        "data-dev",
        terraform_type(),
        HashMap::from([
            (
                "forest_token".into(),
                format!("secret://{}/{name}#secret_access_key", org.name),
            ),
            ("out_path".into(), out_file.display().to_string()),
        ]),
        vec![],
    )
    .await
    .unwrap();

    let intent = org.terraform_release("data-dev").await;
    let (status, error) = org.wait_terminal(intent).await;
    assert_eq!(status, "SUCCEEDED", "{error:?}");
    assert_eq!(std::fs::read_to_string(out_file).unwrap(), "sample");
    let logs = org.logs_containing(intent, "token is ***").await;
    assert!(!logs.contains("sample"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_destination_outside_the_secrets_policy_fails_before_terraform_starts() {
    let org = an_org().await;
    org.set_secret("forest-runs-token", VALUE).await;
    org.set_policy(
        "forest-runs-token",
        &["destination:prod-*", "project:billing"],
    )
    .await;
    let out = tempfile::tempdir().unwrap();
    let out_file = out.path().join("token.txt");
    org.terraform_destination("tf-denied", &out_file).await;

    let intent = org.terraform_release("tf-denied").await;
    let (status, error) = org.wait_terminal(intent).await;

    assert_eq!(status, "FAILED");
    let error = error.expect("an error message");
    assert!(error.contains("forest-runs-token"), "{error}");
    assert!(
        error.contains("destination:prod-*, project:billing"),
        "{error}"
    );
    assert!(error.contains("destination:tf-denied"), "{error}");
    assert!(!error.contains(VALUE), "{error}");
    assert!(!out_file.exists());
    let denials = org.denials().await;
    assert_eq!(denials.len(), 1, "{denials:?}");
    assert!(
        denials[0]["used_by"]
            .as_str()
            .unwrap()
            .contains("project:secret-refs"),
        "{denials:?}"
    );
    assert!(org.resolves().await.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_disabled_latest_version_fails_the_release_with_a_clear_error() {
    let org = an_org().await;
    org.set_secret("forest-runs-token", VALUE).await;
    SecretServiceClient::new(org.fx.channel.clone())
        .disable_secret_version(authed(
            &org.admin,
            DisableSecretVersionRequest {
                organisation: org.name.clone(),
                name: "forest-runs-token".into(),
                version: 1,
            },
        ))
        .await
        .expect("disable");
    let out = tempfile::tempdir().unwrap();
    org.terraform_destination("tf-disabled", &out.path().join("t"))
        .await;

    let intent = org.terraform_release("tf-disabled").await;
    let (status, error) = org.wait_terminal(intent).await;

    assert_eq!(status, "FAILED");
    let error = error.expect("an error message");
    assert!(error.contains("version 1"), "{error}");
    assert!(error.contains("disabled"), "{error}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_key_selector_hands_terraform_one_field_of_a_json_secret_and_masks_it() {
    require_terraform();
    let org = an_org().await;
    let selected = "fake-selected-field-0123456789";
    org.set_secret(
        "deployer",
        &format!(r#"{{"access_key":"AKIAFAKEFAKE","secret_key":"{selected}"}}"#),
    )
    .await;
    org.set_policy("deployer", &["destination:tf-key*"]).await;
    let out = tempfile::tempdir().unwrap();
    let out_file = out.path().join("token.txt");
    org.create_destination(
        "tf-key",
        terraform_type(),
        HashMap::from([
            (
                "forest_token".to_string(),
                format!("secret://{}/deployer#secret_key", org.name),
            ),
            ("out_path".to_string(), out_file.display().to_string()),
        ]),
        vec![],
    )
    .await
    .expect("a reference with a key is accepted");

    let intent = org.terraform_release("tf-key").await;
    let (status, error) = org.wait_terminal(intent).await;
    let logs = org.logs_containing(intent, "token is ***").await;
    assert_eq!(status, "SUCCEEDED", "{error:?}\n{logs}");

    assert_eq!(std::fs::read_to_string(&out_file).unwrap(), selected);
    assert!(!logs.contains(selected), "{logs}");
    assert!(
        logs.contains(&format!(
            "forest_token = secret://{}/deployer#secret_key (version 1)",
            org.name
        )),
        "{logs}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_key_the_secret_does_not_have_fails_the_release() {
    let org = an_org().await;
    org.set_secret("deployer", r#"{"access_key":"AKIAFAKEFAKE"}"#)
        .await;
    let out = tempfile::tempdir().unwrap();
    org.create_destination(
        "tf-nokey",
        terraform_type(),
        HashMap::from([
            (
                "forest_token".to_string(),
                format!("secret://{}/deployer#secret_key", org.name),
            ),
            (
                "out_path".to_string(),
                out.path().join("t").display().to_string(),
            ),
        ]),
        vec![],
    )
    .await
    .unwrap();

    let intent = org.terraform_release("tf-nokey").await;
    let (status, error) = org.wait_terminal(intent).await;

    assert_eq!(status, "FAILED");
    let error = error.expect("an error message");
    assert!(error.contains("no field 'secret_key'"), "{error}");
    assert!(!error.contains("AKIAFAKEFAKE"), "{error}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_secret_lists_the_destinations_that_refer_to_it() {
    let org = an_org().await;
    org.set_secret("forest-runs-token", VALUE).await;
    org.set_secret("unused", VALUE).await;
    let out = tempfile::tempdir().unwrap();
    org.terraform_destination("tf-user", &out.path().join("t"))
        .await;

    let secrets = SecretServiceClient::new(org.fx.channel.clone())
        .list_secrets(authed(
            &org.member,
            ListSecretsRequest {
                organisation: org.name.clone(),
            },
        ))
        .await
        .unwrap()
        .into_inner()
        .secrets;

    let used = secrets
        .iter()
        .find(|s| s.name == "forest-runs-token")
        .unwrap();
    assert_eq!(
        used.used_by,
        [SecretUsage {
            kind: "destination".into(),
            name: "tf-user".into(),
            key: "forest_token".into(),
        }]
    );
    let unused = secrets.iter().find(|s| s.name == "unused").unwrap();
    assert!(unused.used_by.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_raw_credential_in_metadata_is_saved_with_a_warning() {
    let org = an_org().await;

    let response = org
        .fx
        .destinations()
        .create_destination(authed(
            &org.admin,
            CreateDestinationRequest {
                organisation: org.name.clone(),
                name: "raw-creds".into(),
                environment: org.environment.clone(),
                metadata: HashMap::from([
                    ("git_token".to_string(), "fake-raw-token".to_string()),
                    ("region".to_string(), "eu-west-1".to_string()),
                ]),
                r#type: Some(terraform_type()),
                sensitive_keys: vec!["git_token".into()],
            },
        ))
        .await
        .expect("a raw value is warned about, not refused")
        .into_inner();
    assert_eq!(response.warnings.len(), 1, "{:?}", response.warnings);
    assert!(response.warnings[0].contains("git_token"));
    assert!(response.warnings[0].contains("move-to-secret"));
    assert!(!response.warnings[0].contains("fake-raw-token"));

    let response = org
        .fx
        .destinations()
        .update_destination(authed(
            &org.admin,
            UpdateDestinationRequest {
                organisation: org.name.clone(),
                name: "raw-creds".into(),
                metadata: HashMap::from([(
                    "git_token".to_string(),
                    format!("secret://{}/git", org.name),
                )]),
                merge_metadata: true,
                ..Default::default()
            },
        ))
        .await
        .unwrap()
        .into_inner();
    assert!(response.warnings.is_empty(), "{:?}", response.warnings);
}

#[tokio::test(flavor = "multi_thread")]
async fn environment_and_project_selectors_refuse_other_environments_and_projects() {
    for (i, selector) in ["environment:another-env", "project:another-project"]
        .into_iter()
        .enumerate()
    {
        let org = an_org().await;
        org.set_secret("forest-runs-token", VALUE).await;
        org.set_policy("forest-runs-token", &[selector]).await;
        let out = tempfile::tempdir().unwrap();
        let name = format!("tf-scope-{i}");
        org.terraform_destination(&name, &out.path().join("t"))
            .await;

        let intent = org.terraform_release(&name).await;
        let (status, error) = org.wait_terminal(intent).await;

        assert_eq!(status, "FAILED", "{selector}");
        let error = error.expect("an error message");
        assert!(error.contains(selector), "{error}");
        assert!(
            error.contains(&format!("environment:{}", org.environment)),
            "{error}"
        );
        assert!(error.contains("project:secret-refs"), "{error}");
        assert_eq!(org.denials().await.len(), 1, "{selector}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn only_an_admin_points_a_destination_at_a_secret_with_a_use_policy() {
    let org = an_org().await;
    org.set_secret("restricted", VALUE).await;
    org.set_secret("open", VALUE).await;
    org.set_policy("restricted", &["destination:prod-*"]).await;
    let create = |token: String, name: &str, secret: &str| {
        let fx = &org.fx;
        let request = CreateDestinationRequest {
            organisation: org.name.clone(),
            name: name.into(),
            environment: org.environment.clone(),
            metadata: HashMap::from([(
                "forest_token".to_string(),
                format!("secret://{}/{secret}", org.name),
            )]),
            r#type: Some(terraform_type()),
            sensitive_keys: vec![],
        };
        async move {
            fx.destinations()
                .create_destination(authed(&token, request))
                .await
        }
    };

    let err = create(org.member.clone(), "prod-sneaky", "restricted")
        .await
        .expect_err("a member must not reach a restricted secret by naming a destination");
    assert_eq!(err.code(), tonic::Code::PermissionDenied, "{err:?}");
    assert!(err.message().contains("restricted"), "{err:?}");

    create(org.member.clone(), "member-open", "open")
        .await
        .expect("a secret without a policy stays open to members");
    create(org.admin.clone(), "prod-eu", "restricted")
        .await
        .expect("an admin may");

    let err = org
        .fx
        .destinations()
        .update_destination(authed(
            &org.member,
            UpdateDestinationRequest {
                organisation: org.name.clone(),
                name: "member-open".into(),
                metadata: HashMap::from([(
                    "forest_token".to_string(),
                    format!("secret://{}/restricted", org.name),
                )]),
                merge_metadata: true,
                ..Default::default()
            },
        ))
        .await
        .expect_err("nor by updating one");
    assert_eq!(err.code(), tonic::Code::PermissionDenied, "{err:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_double_star_selector_covers_destination_names_with_slashes() {
    let org = an_org().await;
    org.set_secret("forest-runs-token", VALUE).await;
    org.set_policy("forest-runs-token", &["destination:tf/**"])
        .await;
    let out = tempfile::tempdir().unwrap();
    org.terraform_destination("tf/home/001", &out.path().join("t"))
        .await;

    let intent = org.terraform_release("tf/home/001").await;
    let (_, error) = org.wait_terminal(intent).await;

    assert!(
        !error.as_deref().unwrap_or_default().contains("use policy"),
        "{error:?}"
    );
    assert!(org.denials().await.is_empty());
    assert_eq!(
        org.resolves().await.len(),
        1,
        "the policy let the release resolve it"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn terraform_phase_credentials_refuse_a_direct_deploy_before_resolving_either_key() {
    let org = an_org().await;
    let destination = "split-prod";
    let artifact = org
        .upload(vec![(
            destination.into(),
            format!(
                "{}/{destination}/forest/terraform@1/main.tf",
                org.environment
            ),
            ROOT.into(),
        )])
        .await;
    let project: uuid::Uuid = sqlx::query_scalar(
        "SELECT id FROM projects WHERE organisation = $1 AND project = 'secret-refs'",
    )
    .bind(&org.name)
    .fetch_one(&org.fx.db)
    .await
    .unwrap();
    let metadata = HashMap::from([
        ("forest_release_project_id".into(), project.to_string()),
        (
            "forest_plan_secret".into(),
            format!("secret://{}/not-set-plan", org.name),
        ),
        (
            "forest_apply_secret".into(),
            format!("secret://{}/not-set-apply", org.name),
        ),
    ]);
    org.create_destination(destination, terraform_type(), metadata, vec![])
        .await
        .unwrap();

    let update = UpdateDestinationRequest {
        organisation: org.name.clone(),
        name: destination.into(),
        metadata: HashMap::from([("aws_credentials".into(), "server".into())]),
        merge_metadata: true,
        ..Default::default()
    };
    let err = org
        .fx
        .destinations()
        .update_destination(authed(&org.admin, update.clone()))
        .await
        .unwrap_err();
    assert_eq!(err.code(), tonic::Code::InvalidArgument);
    let err = org
        .fx
        .destinations()
        .update_destination(authed(
            &org.member,
            UpdateDestinationRequest {
                metadata: HashMap::new(),
                merge_metadata: false,
                ..update
            },
        ))
        .await
        .unwrap_err();
    assert_eq!(err.code(), tonic::Code::PermissionDenied);

    let denied = org
        .fx
        .destinations()
        .delete_destination(authed(
            &org.member,
            DeleteDestinationRequest {
                organisation: org.name.clone(),
                name: destination.into(),
            },
        ))
        .await
        .unwrap_err();
    assert_eq!(denied.code(), tonic::Code::PermissionDenied);

    let intent = org.release(&artifact, destination).await;
    let (status, error) = org.wait_terminal(intent).await;
    assert_eq!(status, "FAILED");
    assert!(error.is_some_and(|error| error.contains("require a saved plan")));
    assert!(org.states().await.is_empty());
    assert!(org.resolves().await.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_member_cannot_change_a_destination_that_refers_to_a_restricted_secret() {
    let org = an_org().await;
    org.set_secret("restricted", VALUE).await;
    org.set_policy("restricted", &["destination:flux-*"]).await;
    let flux = DestinationType {
        organisation: "forest".into(),
        name: "flux".into(),
        version: 1,
        description: String::new(),
        fields: vec![],
    };
    let metadata = |token: &str| {
        HashMap::from([
            ("cluster_name".to_string(), "c".to_string()),
            ("namespace".to_string(), "n".to_string()),
            (
                "git_url".to_string(),
                "https://git.example.invalid/org/gitops.git".to_string(),
            ),
            ("git_username".to_string(), "bot".to_string()),
            ("git_token".to_string(), token.to_string()),
        ])
    };
    org.create_destination(
        "flux-prod",
        flux.clone(),
        metadata(&format!("secret://{}/restricted", org.name)),
        vec![],
    )
    .await
    .expect("an admin creates it");
    org.create_destination("flux-open", flux, metadata("not-a-secret-ref"), vec![])
        .await
        .expect("an admin creates an unrestricted one");

    let update = |name: &str, request: UpdateDestinationRequest| {
        let fx = &org.fx;
        let token = org.member.clone();
        let request = UpdateDestinationRequest {
            organisation: org.name.clone(),
            name: name.into(),
            ..request
        };
        async move {
            fx.destinations()
                .update_destination(authed(&token, request))
                .await
        }
    };
    let repoint = || UpdateDestinationRequest {
        metadata: HashMap::from([(
            "git_url".to_string(),
            "https://attacker.example.invalid/steal.git".to_string(),
        )]),
        merge_metadata: true,
        ..Default::default()
    };

    let err = update("flux-prod", repoint())
        .await
        .expect_err("the merged reference survives, so this must be refused");
    assert_eq!(err.code(), tonic::Code::PermissionDenied, "{err:?}");
    let err = update(
        "flux-prod",
        UpdateDestinationRequest {
            set_sensitive_keys: true,
            sensitive_keys: vec!["git_url".into()],
            merge_metadata: true,
            ..Default::default()
        },
    )
    .await
    .expect_err("nor its sensitive keys");
    assert_eq!(err.code(), tonic::Code::PermissionDenied, "{err:?}");
    assert_eq!(
        org.destination("flux-prod").await.metadata["git_url"],
        "https://git.example.invalid/org/gitops.git"
    );

    update("flux-open", repoint())
        .await
        .expect("a member still updates a destination without restricted references");
}
