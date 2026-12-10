use std::time::Duration;

use anyhow::Context;
use async_trait::async_trait;
use serde::Deserialize;

#[cfg(any(test, feature = "fake"))]
pub mod fake;
mod lifecycle;

pub use lifecycle::{EcsLifecycle, Timing};

pub const METADATA_ENV: &str = "ECS_CONTAINER_METADATA_URI_V4";
pub const AGENT_ENV: &str = "ECS_AGENT_URI";

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct TaskMetadata {
    #[serde(rename = "Cluster")]
    pub cluster: String,
    #[serde(rename = "TaskARN")]
    pub task_arn: String,
    #[serde(rename = "Family", default)]
    pub family: String,
    #[serde(rename = "Revision", default)]
    pub revision: String,
    #[serde(rename = "DesiredStatus")]
    pub desired_status: String,
}

impl TaskMetadata {
    /// ECS sets the desired status to STOPPED as soon as it decides to stop
    /// the task, well before SIGTERM, which waits for load-balancer
    /// deregistration.
    pub fn is_stopping(&self) -> bool {
        self.desired_status == "STOPPED"
    }
}

pub fn parse_metadata(body: &[u8]) -> anyhow::Result<TaskMetadata> {
    serde_json::from_slice(body).context("parse the ECS task metadata")
}

/// The agent answers 200 with `protection`, or with `failure` or `error` when
/// it could not apply the change, so the status code alone is not enough.
pub fn check_protection_response(body: &[u8]) -> anyhow::Result<()> {
    let value: serde_json::Value =
        serde_json::from_slice(body).context("parse the task protection response")?;
    for key in ["failure", "error"] {
        if let Some(detail) = value.get(key).filter(|v| !v.is_null()) {
            anyhow::bail!("task protection {key}: {detail}");
        }
    }
    anyhow::ensure!(
        value.get("protection").is_some_and(|v| !v.is_null()),
        "task protection response has no protection: {value}"
    );
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Deployment {
    /// This task belongs to the service's PRIMARY deployment, or the newer
    /// deployment has no running task yet, or the task is not part of a
    /// service at all.
    Current,
    Superseded {
        mine: String,
        primary: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceDeployment {
    pub id: String,
    pub status: String,
    pub running_count: i32,
}

/// A failed deployment whose tasks never run leaves the old task in charge:
/// it counts as superseded only once the PRIMARY deployment runs a task.
/// A rollback is a new PRIMARY, so it is handled the same way.
pub fn deployment_of(started_by: &str, deployments: &[ServiceDeployment]) -> Deployment {
    let Some(primary) = deployments.iter().find(|d| d.status == "PRIMARY") else {
        return Deployment::Current;
    };
    if primary.id == started_by || primary.running_count < 1 {
        return Deployment::Current;
    }
    Deployment::Superseded {
        mine: started_by.to_string(),
        primary: primary.id.clone(),
    }
}

#[async_trait]
pub trait EcsTask: Send + Sync {
    async fn metadata(&self) -> anyhow::Result<TaskMetadata>;
    async fn set_protection(&self, enabled: bool, expires_in: Duration) -> anyhow::Result<()>;
    async fn deployment(&self, task: &TaskMetadata) -> anyhow::Result<Deployment>;
}

pub struct LocalTask {
    http: reqwest::Client,
    metadata_uri: String,
    agent_uri: String,
    ecs: tokio::sync::OnceCell<aws_sdk_ecs::Client>,
    membership: tokio::sync::OnceCell<Option<Membership>>,
}

#[derive(Debug, Clone)]
struct Membership {
    service: String,
    started_by: String,
}

impl LocalTask {
    /// `None` off ECS, where neither endpoint exists.
    pub fn from_env() -> Option<Self> {
        let metadata_uri = std::env::var(METADATA_ENV).ok()?;
        let agent_uri = std::env::var(AGENT_ENV).ok()?;
        Some(Self::new(metadata_uri, agent_uri))
    }

    pub fn new(metadata_uri: String, agent_uri: String) -> Self {
        // reqwest panics on build when another crate turns on its rustls
        // feature and no provider is installed; the endpoints are plain HTTP,
        // so any provider will do. forest-server installs the same one.
        let _ = rustls::crypto::ring::default_provider().install_default();
        Self {
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(5))
                .build()
                .expect("a plain HTTP client builds"),
            metadata_uri,
            agent_uri,
            ecs: tokio::sync::OnceCell::new(),
            membership: tokio::sync::OnceCell::new(),
        }
    }

    async fn ecs(&self, cluster_arn: &str) -> &aws_sdk_ecs::Client {
        self.ecs
            .get_or_init(|| async {
                let mut loader = aws_config::defaults(aws_config::BehaviorVersion::latest());
                if let Some(region) = cluster_arn.split(':').nth(3).filter(|r| !r.is_empty()) {
                    loader = loader.region(aws_config::Region::new(region.to_string()));
                }
                aws_sdk_ecs::Client::new(&loader.load().await)
            })
            .await
    }

    async fn membership(&self, task: &TaskMetadata) -> anyhow::Result<Option<Membership>> {
        self.membership
            .get_or_try_init(|| async {
                let described = self
                    .ecs(&task.cluster)
                    .await
                    .describe_tasks()
                    .cluster(&task.cluster)
                    .tasks(&task.task_arn)
                    .send()
                    .await
                    .context("describe this ECS task")?;
                let found = described
                    .tasks()
                    .first()
                    .context("ECS did not describe this task")?;
                let service = found.group().and_then(|g| g.strip_prefix("service:"));
                let started_by = found.started_by().filter(|s| s.starts_with("ecs-svc/"));
                Ok::<_, anyhow::Error>(match (service, started_by) {
                    (Some(service), Some(started_by)) => Some(Membership {
                        service: service.to_string(),
                        started_by: started_by.to_string(),
                    }),
                    _ => None,
                })
            })
            .await
            .cloned()
    }
}

#[async_trait]
impl EcsTask for LocalTask {
    async fn metadata(&self) -> anyhow::Result<TaskMetadata> {
        let body = self
            .http
            .get(format!("{}/task", self.metadata_uri))
            .send()
            .await
            .context("read the ECS task metadata")?
            .error_for_status()
            .context("read the ECS task metadata")?
            .bytes()
            .await?;
        parse_metadata(&body)
    }

    async fn set_protection(&self, enabled: bool, expires_in: Duration) -> anyhow::Result<()> {
        let mut request = serde_json::json!({ "ProtectionEnabled": enabled });
        if enabled {
            request["ExpiresInMinutes"] = (expires_in.as_secs() / 60).max(1).into();
        }
        let body = self
            .http
            .put(format!("{}/task-protection/v1/state", self.agent_uri))
            .json(&request)
            .send()
            .await
            .context("set ECS task protection")?
            .bytes()
            .await?;
        check_protection_response(&body)
    }

    async fn deployment(&self, task: &TaskMetadata) -> anyhow::Result<Deployment> {
        let Some(membership) = self.membership(task).await? else {
            return Ok(Deployment::Current);
        };
        let described = self
            .ecs(&task.cluster)
            .await
            .describe_services()
            .cluster(&task.cluster)
            .services(&membership.service)
            .send()
            .await
            .context("describe this task's ECS service")?;
        let service = described
            .services()
            .first()
            .context("ECS did not describe this task's service")?;
        let deployments: Vec<ServiceDeployment> = service
            .deployments()
            .iter()
            .map(|d| ServiceDeployment {
                id: d.id().unwrap_or_default().to_string(),
                status: d.status().unwrap_or_default().to_string(),
                running_count: d.running_count(),
            })
            .collect();
        Ok(deployment_of(&membership.started_by, &deployments))
    }
}

/// Each claim protects the task for this long from that claim, without
/// renewal: on Fargate, whose stop timeout is capped at 120s, this is how long
/// a deployment waits for the newest step.
pub const PROTECTION: Duration = Duration::from_secs(20 * 60);

pub const FARGATE_STOP_BUDGET: Duration = Duration::from_secs(120);

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    const FARGATE_TASK: &str = r#"{
        "Cluster": "arn:aws:ecs:eu-west-1:462774209206:cluster/infrastructure-platform",
        "TaskARN": "arn:aws:ecs:eu-west-1:462774209206:task/infrastructure-platform/55bb6266a1b84c7f9d0e0c1f2a3b4c5d",
        "Family": "forest",
        "Revision": "212",
        "DesiredStatus": "RUNNING",
        "KnownStatus": "RUNNING",
        "Limits": { "CPU": 1, "Memory": 2048 },
        "PullStartedAt": "2026-12-03T21:15:40.000Z",
        "PullStoppedAt": "2026-12-03T21:15:48.000Z",
        "AvailabilityZone": "eu-west-1a",
        "LaunchType": "FARGATE",
        "Containers": [],
        "ClockDrift": { "ClockErrorBound": 0.5, "ReferenceTimestamp": "2026-12-03T21:15:00Z", "ClockSynchronizationStatus": "SYNCHRONIZED" },
        "EphemeralStorageMetrics": { "Utilized": 600, "Reserved": 20496 }
    }"#;

    #[test]
    fn fargate_metadata_parses_and_a_running_task_is_not_stopping() {
        let meta = parse_metadata(FARGATE_TASK.as_bytes()).unwrap();
        assert_eq!(meta.family, "forest");
        assert_eq!(meta.revision, "212");
        assert!(meta.task_arn.ends_with("/55bb6266a1b84c7f9d0e0c1f2a3b4c5d"));
        assert!(!meta.is_stopping());

        let stopping = FARGATE_TASK.replace(
            r#""DesiredStatus": "RUNNING""#,
            r#""DesiredStatus": "STOPPED""#,
        );
        assert!(parse_metadata(stopping.as_bytes()).unwrap().is_stopping());
    }

    #[test]
    fn a_protection_response_counts_only_when_it_holds_protection() {
        check_protection_response(
            br#"{"protection":{"ExpirationDate":"2026-12-03T22:17:04Z","ProtectionEnabled":true,"TaskArn":"arn"}}"#,
        )
        .unwrap();

        let failure = check_protection_response(
            br#"{"failure":{"Arn":"arn","Detail":null,"Reason":"TASK_NOT_VALID"}}"#,
        )
        .unwrap_err()
        .to_string();
        assert!(failure.contains("TASK_NOT_VALID"), "got {failure}");

        let error = check_protection_response(
            br#"{"error":{"Arn":"arn","Code":"AccessDeniedException","Message":"not allowed"}}"#,
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("AccessDeniedException"), "got {error}");

        assert!(check_protection_response(b"{}").is_err());
        assert!(check_protection_response(b"not json").is_err());
    }

    fn deployment(id: &str, status: &str, running_count: i32) -> ServiceDeployment {
        ServiceDeployment {
            id: id.into(),
            status: status.into(),
            running_count,
        }
    }

    #[test]
    fn a_task_is_superseded_only_once_another_primary_deployment_runs_a_task() {
        let mine = "ecs-svc/1111";
        assert_eq!(
            deployment_of(mine, &[deployment(mine, "PRIMARY", 1)]),
            Deployment::Current
        );
        assert_eq!(
            deployment_of(
                mine,
                &[
                    deployment("ecs-svc/2222", "PRIMARY", 1),
                    deployment(mine, "ACTIVE", 1)
                ]
            ),
            Deployment::Superseded {
                mine: mine.into(),
                primary: "ecs-svc/2222".into()
            }
        );
        assert_eq!(
            deployment_of(
                mine,
                &[
                    deployment("ecs-svc/2222", "PRIMARY", 0),
                    deployment(mine, "ACTIVE", 1)
                ]
            ),
            Deployment::Current,
            "a newer deployment that runs no task yet (or never will) does not take over"
        );
        assert_eq!(deployment_of(mine, &[]), Deployment::Current);
    }

    async fn agent(response: &'static str) -> (String, Arc<std::sync::Mutex<Vec<String>>>) {
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let app = axum::Router::new()
            .route("/task", axum::routing::get(|| async { FARGATE_TASK }))
            .route(
                "/task-protection/v1/state",
                axum::routing::put({
                    let seen = seen.clone();
                    move |body: String| async move {
                        seen.lock().unwrap().push(body);
                        response
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.ok() });
        (url, seen)
    }

    #[tokio::test]
    async fn the_local_task_reads_metadata_and_sets_protection_through_the_agent() {
        let (url, seen) = agent(r#"{"protection":{"ProtectionEnabled":true}}"#).await;
        let task = LocalTask::new(url.clone(), url);

        assert_eq!(task.metadata().await.unwrap().revision, "212");
        task.set_protection(true, Duration::from_secs(3600))
            .await
            .unwrap();
        task.set_protection(false, Duration::from_secs(3600))
            .await
            .unwrap();

        let seen: Vec<serde_json::Value> = seen
            .lock()
            .unwrap()
            .iter()
            .map(|b| serde_json::from_str(b).unwrap())
            .collect();
        assert_eq!(
            seen,
            vec![
                serde_json::json!({"ProtectionEnabled": true, "ExpiresInMinutes": 60}),
                serde_json::json!({"ProtectionEnabled": false}),
            ]
        );
    }

    #[tokio::test]
    async fn an_agent_failure_is_an_error_although_the_status_is_200() {
        let (url, _) = agent(r#"{"failure":{"Reason":"TASK_NOT_VALID"}}"#).await;
        let task = LocalTask::new(url.clone(), url);
        assert!(
            task.set_protection(true, Duration::from_secs(3600))
                .await
                .is_err()
        );
    }
}
