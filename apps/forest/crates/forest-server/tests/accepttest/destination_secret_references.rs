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
