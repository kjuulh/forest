use std::{collections::BTreeMap, net::SocketAddr, process::Stdio, sync::Arc};

use anyhow::Context;
use axum::{
    Json,
    body::Bytes,
    extract::{FromRequest, Path, Query, Request, State as AState},
    routing::post,
};
use axum::{response::IntoResponse, routing::get};
use forest_domain::native_route::{Route, bootstrap};
use forest_domain::pr_preview::PullRequestPreview;
use forest_domain::terraform_output_values::OutputValues;
use forest_domain::terraform_state::{Operation, Scope};
use forest_features::sagas::pr_preview_plan::PreviewReport;
use forest_infrastructure::ports::terraform::reader::proposal::{Phase, Run as ProposalRun};
use forest_infrastructure::ports::terraform::{
    CATALOG, NORMAL_MODULE_CATALOG, NORMAL_MODULE_MIRROR_KEY, OpenTofu, PROFILE_KEY,
    approved_plan_with_modules, read_plan_with_modules, reader, stage_normal_modules,
};
use forest_models::Destination;

use http::StatusCode;
use notmad::{Component, ComponentInfo, MadError};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWriteExt, BufReader},
    net::TcpListener,
};
use tokio_util::sync::CancellationToken;
use tower_http::trace::TraceLayer;
use tracing::Span;

mod proposed {
    use std::path::Path;

    use forest_infrastructure::ports::terraform::use_disposable_backend;
    use forest_persistence::repositories::pr_preview;
    use sqlx::PgConnection;
    use uuid::Uuid;

    use super::*;

    const STATE_FILE: &str = "terraform.tfstate";
    const MAX_PLAN_JSON_BYTES: u64 = 64 * 1024 * 1024;

    pub(super) fn enabled(destination: &Destination) -> bool {
        destination.metadata.contains_key("forest_github_source")
    }

    impl TerraformV1Destination {
        pub(super) async fn github_execution(
            &self,
            release: &ReleaseItem,
            destination: &Destination,
        ) -> anyhow::Result<bool> {
            if !enabled(destination) {
                return Ok(false);
            }
            // Destination metadata is not authority to bypass the bootstrap worker.
            // Only a trusted admission froze this destination on the plan stage.
            let bound = forest_persistence::repositories::github_source::execution(
                &self.tf_state.db,
                release.id,
                release.artifact,
            )
            .await?
            .context("missing admitted GitHub Terraform release")?;
            anyhow::ensure!(
                bound.destination_id == release.destination_id,
                "wrong GitHub destination"
            );
            Ok(true)
        }

        pub(super) async fn refuse_proposed_apply(
            &self,
            release: &ReleaseItem,
        ) -> anyhow::Result<()> {
            anyhow::ensure!(
                self.preview_metadata(release).await?.is_none(),
                "a proposed Terraform plan cannot deploy"
            );
            Ok(())
        }

        pub(super) async fn run_proposed_plan(
            &self,
            logger: &DestinationLogger,
            release: &ReleaseItem,
            destination: &Destination,
            annotation: Uuid,
            preview: &PullRequestPreview,
        ) -> anyhow::Result<String> {
            let job = release_jobs::current()
                .context("proposed plan requires a leased job")?
                .job;
            job.check_leased(&mut *self.tf_state.db.acquire().await?)
                .await?;
            let result = self.proposed_summary(logger, release, destination).await;
            let mut tx = self.tf_state.db.begin().await?;
            job.check_leased(&mut tx).await?;
            let result = match result {
                Ok((version, summary)) => {
                    match snapshot(&mut tx, release, destination, false).await {
                        Ok((current, _)) if current == version => Ok(summary),
                        Ok(_) => Err(failure(
                            "stale",
                            "Terraform state changed during the proposed plan",
                        )),
                        Err(_) => Err(failure("unavailable", "Terraform state unavailable")),
                    }
                }
                Err(failure) => Err(failure),
            };
            match result {
                Ok(summary) => {
                    pr_preview::record_preview_ready(
                        &mut *tx,
                        annotation,
                        &summary.summary_json,
                        &summary.diff_json,
                    )
                    .await?;
                    tx.commit().await?;
                    self.emit_preview_event(release, destination, preview, "ready")
                        .await;
                    Ok(summary.totals)
                }
                Err(failure) => {
                    let written = pr_preview::record_preview_failure_if_pending(
                        &mut *tx,
                        annotation,
                        failure.code,
                    )
                    .await?;
                    tx.commit().await?;
                    if written {
                        self.emit_preview_event(release, destination, preview, failure.code)
                            .await;
                    }
                    Err(failure.error)
                }
            }
        }

        async fn proposed_summary(
            &self,
            logger: &DestinationLogger,
            release: &ReleaseItem,
            destination: &Destination,
        ) -> Result<(i64, PreviewReport), PreviewPlanFailure> {
            let staged = self.stage(release, destination).await.map_err(|_| {
                failure("unavailable", "could not stage the proposed Terraform root")
            })?;
            // Staging is shared with saved plan/apply and module materialization.
            // Seal its directory before placing a state copy or credentials in it.
            let mut env = self
                .validation_env(release, destination)
                .await
                .map_err(|_| failure("unavailable", "proposed Terraform engine unavailable"))?;
            let result = async {
                private_scratch(&staged.root, &mut env).await.map_err(|_| {
                    failure("unavailable", "private Terraform workspace unavailable")
                })?;
                let mut conn = self
                    .tf_state
                    .db
                    .acquire()
                    .await
                    .map_err(|_| failure("unavailable", "Terraform state unavailable"))?;
                let (version, state) = snapshot(&mut conn, release, destination, true)
                    .await
                    .map_err(|_| failure("unavailable", "Terraform state unavailable"))?;
                drop(conn);
                let state = state.ok_or_else(|| {
                    failure(
                        "unavailable",
                        "Terraform state exceeds the proposed plan size limit",
                    )
                })?;
                let dir = &staged.dirs[0];
                use_disposable_backend(dir).await.map_err(|_| {
                    failure(
                        "unavailable",
                        "could not isolate the proposed Terraform backend",
                    )
                })?;
                write_snapshot(dir, state.as_bytes()).await.map_err(|_| {
                    failure(
                        "unavailable",
                        "could not stage a private Terraform snapshot",
                    )
                })?;
                drop(state);
                let (plan, display) = plan_on_snapshot(logger, destination, dir, &env)
                    .await
                    .map_err(|error| {
                        if crate::release_drain::interruption(&error).is_some() {
                            PreviewPlanFailure::new("unavailable", error)
                        } else {
                            failure("execution_failed", "proposed Terraform plan failed")
                        }
                    })?;
                // Without the owner's opt-in the display is empty: never publish
                // arbitrary provider output from a proposed root.
                let summary = self.preview_report(destination, &plan, &display)?;
                for line in summary.resources.lines() {
                    logger.log_stdout(line);
                }
                Ok((version, summary))
            }
            .await;
            if let Err(e) = tokio::fs::remove_dir_all(&staged.root).await
                && e.kind() != std::io::ErrorKind::NotFound
            {
                return Err(failure(
                    "unavailable",
                    "could not remove the private Terraform workspace",
                ));
            }
            result
        }
    }

    fn failure(code: &'static str, message: &'static str) -> PreviewPlanFailure {
        PreviewPlanFailure::new(code, anyhow::Error::msg(message))
    }

    /// Resolve the same locator as the ordinary backend without claiming shared
    /// state or creating any binding. Read only the current head of this tenant's
    /// bound plaintext scope. At publication, request the version only.
    async fn snapshot(
        conn: &mut PgConnection,
        release: &ReleaseItem,
        destination: &Destination,
        content: bool,
    ) -> anyhow::Result<(i64, Option<String>)> {
        let project = release.project_id.to_string();
        let legacy = TerraformStateStore::legacy_state_id(&destination.environment, &project);
        let scoped = TerraformStateStore::destination_state_id(
            &destination.environment,
            &project,
            &destination.name,
        );
        forest_persistence::repositories::github_source::state_head(
            conn,
            release.destination_id,
            &destination.organisation,
            &destination.name,
            &destination.environment,
            &project,
            &legacy,
            &scoped,
            content,
        )
        .await
    }

    async fn private_scratch(root: &Path, env: &mut RunEnv) -> anyhow::Result<()> {
        use std::os::unix::fs::PermissionsExt;

        tokio::fs::set_permissions(root, std::fs::Permissions::from_mode(0o700)).await?;
        let scratch = root.join(".forest-proposed");
        tokio::fs::create_dir(&scratch).await?;
        for name in ["home", "tmp", "cache", "config", "data"] {
            tokio::fs::create_dir(scratch.join(name)).await?;
        }
        env.scratch = Some(scratch);
        Ok(())
    }

    async fn write_snapshot(dir: &Path, bytes: &[u8]) -> anyhow::Result<()> {
        let mut state = tokio::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(dir.join(STATE_FILE))
            .await?;
        state.write_all(bytes).await?;
        state.flush().await?;
        Ok(())
    }

    pub(super) async fn plan_on_snapshot(
        logger: &DestinationLogger,
        destination: &Destination,
        dir: &Path,
        env: &RunEnv,
    ) -> anyhow::Result<(serde_json::Value, String)> {
        anyhow::ensure!(
            tokio::fs::try_exists(dir.join(LOCK_FILE)).await?,
            "missing provider lock"
        );
        let (code, _) = proposed_command(
            logger,
            destination,
            dir,
            env,
            &["init", "-input=false", "-lockfile=readonly"],
            false,
        )
        .await?;
        anyhow::ensure!(code == 0, "proposed Terraform init failed");
        let (code, _) = proposed_command(
            logger,
            destination,
            dir,
            env,
            &[
                "plan",
                "-input=false",
                "-lock=false",
                "-detailed-exitcode",
                "-out",
                PLAN_FILE,
            ],
            false,
        )
        .await?;
        anyhow::ensure!(matches!(code, 0 | 2), "proposed Terraform plan failed");
        let (code, output) = proposed_command(
            logger,
            destination,
            dir,
            env,
            &["show", "-json", PLAN_FILE],
            true,
        )
        .await?;
        anyhow::ensure!(code == 0, "proposed Terraform show failed");
        let plan = serde_json::from_slice(&output).context("invalid proposed plan document")?;
        if !super::publishes_plan_excerpt(destination) {
            return Ok((plan, String::new()));
        }
        let (code, display) = proposed_command(
            logger,
            destination,
            dir,
            env,
            &["show", "-no-color", PLAN_FILE],
            true,
        )
        .await?;
        anyhow::ensure!(code == 0, "proposed Terraform show failed");
        Ok((plan, logger.mask(&String::from_utf8_lossy(&display))))
    }

    async fn proposed_command(
        logger: &DestinationLogger,
        destination: &Destination,
        dir: &Path,
        env: &RunEnv,
        args: &[&str],
        capture: bool,
    ) -> anyhow::Result<(i32, Vec<u8>)> {
        crate::release_drain::ensure_not_interrupted()?;
        let (mut command, _inputs) =
            logged_command(logger, destination, dir, env, args, true).await?;
        let mut child = command
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .stdout(if capture {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .kill_on_drop(true)
            .process_group(0)
            .spawn()?;
        let _group = ProcessGroupGuard {
            pgid: child.id().and_then(|id| i32::try_from(id).ok()),
        };
        let output = child.stdout.take();
        let (status, data) = tokio::try_join!(
            async {
                Ok::<_, anyhow::Error>(crate::release_drain::wait_interruptible(&mut child).await?)
            },
            async {
                let mut data = Vec::new();
                if let Some(output) = output {
                    output
                        .take(MAX_PLAN_JSON_BYTES + 1)
                        .read_to_end(&mut data)
                        .await?;
                    anyhow::ensure!(
                        data.len() as u64 <= MAX_PLAN_JSON_BYTES,
                        "proposed plan JSON exceeds limit"
                    );
                }
                Ok(data)
            },
        )?;
        Ok((status.code().unwrap_or(-1), data))
    }

    #[cfg(test)]
    mod tests {
        use super::super::tests::{TERRAFORM_EXE_LOCK, destination_with};
        use super::*;

        #[tokio::test]
        async fn proposed_plan_uses_the_copied_state_instead_of_the_artifacts_http_backend()
        -> anyhow::Result<()> {
            let _exe = TERRAFORM_EXE_LOCK.lock().await;
            let temp = tempfile::tempdir()?;
            let dir = temp.path();
            tokio::fs::write(
                dir.join("providers.tf"),
                r#"
    terraform {
        backend "remote" { organization = "fixture" }
    }
    module "local" { source = "./local" }
    output "changed" { value = module.local.result }
    "#,
            )
            .await?;
            tokio::fs::write(
                dir.join("forest_override.tf"),
                r#"
    terraform {
        backend "http" { address = "http://127.0.0.1:1/not-a-backend" }
    }
    "#,
            )
            .await?;
            tokio::fs::create_dir(dir.join("local")).await?;
            tokio::fs::write(
                dir.join("local/main.tf"),
                r#"output "result" { value = "after" }"#,
            )
            .await?;
            let lock = "# no external providers\n";
            tokio::fs::write(dir.join(LOCK_FILE), lock).await?;
            let before = br#"{"version":4,"terraform_version":"1.13.11","serial":42,"lineage":"4a379b09-3b16-4291-b89f-8779b3c079d2","outputs":{"changed":{"value":"before","type":"string"}},"resources":[]}"#;
            let mut env = RunEnv::default();
            private_scratch(dir, &mut env).await?;
            use_disposable_backend(dir).await?;
            write_snapshot(dir, before).await?;
            let (plan, display) = plan_on_snapshot(
                &DestinationLogger::detached(),
                &destination_with(&[]),
                dir,
                &env,
            )
            .await?;
            assert!(display.is_empty());
            let (_, display) = plan_on_snapshot(
                &DestinationLogger::detached(),
                &destination_with(&[("forest_pr_plan_excerpt", "true")]),
                dir,
                &env,
            )
            .await?;
            assert!(display.contains("changed"));
            assert_eq!(plan["output_changes"]["changed"]["before"], "before");
            assert_eq!(plan["output_changes"]["changed"]["after"], "after");
            assert_eq!(tokio::fs::read(dir.join(STATE_FILE)).await?, before);
            assert_eq!(tokio::fs::read_to_string(dir.join(LOCK_FILE)).await?, lock);
            assert!(write_snapshot(dir, b"cannot overwrite").await.is_err());
            Ok(())
        }

        #[sqlx::test(migrations = "./migrations")]
        async fn proposed_snapshot_requires_the_bound_tenant_and_reads_only_the_latest_head(
            db: PgPool,
        ) -> anyhow::Result<()> {
            let mut destination = destination_with(&[("forest_github_source", "{}")]);
            destination.organisation = "fixture".into();
            let release = ReleaseItem {
                id: Uuid::now_v7(),
                release_intent_id: Uuid::now_v7(),
                artifact: Uuid::now_v7(),
                project_id: Uuid::now_v7(),
                destination_id: Uuid::now_v7(),
                status: "RUNNING".into(),
                project: "fixture".into(),
            };
            let mut conn = db.acquire().await?;
            sqlx::query("INSERT INTO organisations(id,name) VALUES(gen_random_uuid(),'fixture')")
                .execute(&mut *conn)
                .await?;
            sqlx::query("WITH e AS (
                INSERT INTO environments(id,organisation,name) VALUES(gen_random_uuid(),'fixture',$2) RETURNING id
            ) INSERT INTO destinations(id,name,environment,organisation,type_organisation,type_name,type_version,metadata,environment_id)
              SELECT $1,$3,$2,'fixture','forest','terraform',1,
                jsonb_build_object('forest_release_project_id',$4::uuid::text,'forest_github_source','{}'), e.id FROM e")
                .bind(release.destination_id)
                .bind(&destination.environment)
                .bind(&destination.name)
                .bind(release.project_id)
                .execute(&mut *conn).await?;
            let locator = TerraformStateStore::legacy_state_id(
                &destination.environment,
                &release.project_id.to_string(),
            );
            assert!(
                snapshot(&mut conn, &release, &destination, true)
                    .await
                    .is_err()
            );
            sqlx::query("INSERT INTO terraform_state_bindings(state_id,organisation,destination) VALUES($1,'fixture',$2)")
                .bind(&locator).bind(&destination.name)
                .execute(&mut *conn).await?;
            sqlx::query("INSERT INTO terraform_states(id,state_id,content) VALUES (10,$1,'{}'), (11,$1,'{\"serial\":11}')")
                .bind(&locator).execute(&mut *conn).await?;
            assert_eq!(
                snapshot(&mut conn, &release, &destination, true).await?,
                (11, Some("{\"serial\":11}".into()))
            );
            assert_eq!(
                snapshot(&mut conn, &release, &destination, false).await?,
                (11, None)
            );
            destination.organisation = "other-tenant".into();
            assert!(
                snapshot(&mut conn, &release, &destination, true)
                    .await
                    .is_err()
            );
            Ok(())
        }
    }
}

use crate::{
    State,
    destinations::{
        DestinationEdge, DestinationIndex, DriftReport, ValidationReport,
        logger::DestinationLogger,
        terraform_credentials::{self, CredentialKey, Rejection, Verified},
        terraform_locks::{
            self, Holder, JobRecord, LockInfo, OwnerState, StaleLockCheck, StaleLockDecision,
            StateLock,
        },
        terraform_plans::{SavedPlan, TerraformPlanStore},
    },
    services::{
        artifact_staging_registry::ArtifactStagingRegistry,
        change_evidence,
        event_bus::{EventBus, EventPayload},
        integration_events::IntegrationEvents,
        release_jobs::{self, JobScope},
        release_policy::ReleasePolicies,
        release_registry::ReleaseItem,
    },
    temp_dir::TempDirectories,
};

fn resolve_terraform_exe() -> String {
    if let Ok(exe) = std::env::var("TERRAFORM_EXE") {
        if !exe.is_empty() {
            return exe;
        }
    }
    if let Ok(path_var) = std::env::var("PATH") {
        for candidate in ["terraform", "tofu"] {
            for dir in path_var.split(':') {
                let candidate_path = std::path::Path::new(dir).join(candidate);
                if candidate_path.is_file() {
                    return candidate.to_string();
                }
            }
        }
    }
    "terraform".to_string()
}

#[derive(Clone)]
pub struct TerraformStateStore {
    db: PgPool,
    key: CredentialKey,
    stale_lock_after: std::time::Duration,
    replica_gone_after: std::time::Duration,

    pub external_url: String,
}

#[derive(Debug, thiserror::Error)]
#[error("protected Terraform state is held")]
struct ProtectedStateHeld;

#[derive(Debug, thiserror::Error)]
#[error("bootstrap proposal state head changed")]
struct ProposalHeadChanged;

async fn require_legacy(db: impl sqlx::PgExecutor<'_>, state_id: &str) -> anyhow::Result<()> {
    legacy_result(
        forest_persistence::terraform_state::legacy_locator_available(db, state_id)
            .await
            .context("check protected Terraform state binding")?,
        (),
    )
}

fn legacy_result<T>(allowed: bool, result: T) -> anyhow::Result<T> {
    if !allowed {
        return Err(ProtectedStateHeld.into());
    }
    Ok(result)
}

type LockColumns = (
    String,
    String,
    String,
    String,
    String,
    String,
    String,
    String,
    chrono::DateTime<chrono::Utc>,
);

impl TerraformStateStore {
    pub async fn get(&self, project_id: &str) -> anyhow::Result<Option<String>> {
        tracing::debug!(project_id, "get state");
        let row = sqlx::query!(
            r#"
                WITH fence AS MATERIALIZED (SELECT terraform_legacy_locator_available($1) AS allowed)
                SELECT fence.allowed AS "allowed!", v.content AS "content?"
                FROM fence
                LEFT JOIN LATERAL (
                    SELECT content FROM terraform_states
                    WHERE fence.allowed AND state_id = $1
                    ORDER BY id DESC LIMIT 1
                ) v ON TRUE
            "#,
            project_id,
        )
        .fetch_one(&self.db)
        .await
        .context("read terraform state")?;
        legacy_result(row.allowed, row.content)
    }

    pub async fn add(
        &self,
        project_id: &str,
        lock_id: &str,
        state: &str,
        principal: &str,
    ) -> anyhow::Result<()> {
        let mut tx = self.db.begin().await.context("begin state write")?;
        if let Some(job) = job_scope(principal) {
            job.check(&mut tx).await?;
        }
        let row = sqlx::query!(
            r#"
                WITH fence AS MATERIALIZED (SELECT terraform_legacy_locator_available($1) AS allowed)
                SELECT fence.allowed AS "allowed!", l.lock_id AS "lock_id?"
                FROM fence
                LEFT JOIN LATERAL (
                    SELECT lock_id FROM terraform_state_locks
                    WHERE fence.allowed AND state_id = $1 AND operation <> 'native-preview'
                    FOR SHARE
                ) l ON TRUE
            "#,
            project_id,
        )
        .fetch_one(&mut *tx)
        .await
        .context("read terraform state lock")?;
        let lock = legacy_result(row.allowed, row.lock_id)?;
        if lock.as_deref() != Some(lock_id) {
            anyhow::bail!("lock id doesn't match the currently held lock for project");
        }

        tracing::debug!(project_id, "saving state");

        sqlx::query!(
            r#"
                INSERT INTO terraform_states (state_id, content)
                VALUES ($1, $2)
            "#,
            project_id,
            state,
        )
        .execute(&mut *tx)
        .await
        .context("write terraform state")?;

        tx.commit().await.context("commit state write")?;
        Ok(())
    }

    pub async fn resolve_state_id(
        &self,
        destination: &Destination,
        project_id: &str,
    ) -> anyhow::Result<String> {
        let legacy = Self::legacy_state_id(&destination.environment, project_id);

        sqlx::query!(
            r#"
                INSERT INTO terraform_state_bindings (state_id, organisation, destination)
                VALUES ($1, $2, $3)
                ON CONFLICT (state_id) DO NOTHING
            "#,
            legacy,
            destination.organisation,
            destination.name,
        )
        .execute(&self.db)
        .await
        .context("claim legacy terraform state id")?;

        let binding = sqlx::query!(
            r#"SELECT destination, bound_at,
                      CASE WHEN destination = $2 THEN terraform_legacy_locator_available($1)
                           ELSE TRUE END AS "allowed!"
               FROM terraform_state_bindings WHERE state_id = $1"#,
            legacy,
            destination.name,
        )
        .fetch_one(&self.db)
        .await
        .context("read legacy terraform state binding")?;

        if binding.destination == destination.name {
            return legacy_result(binding.allowed, legacy);
        }

        let project_uuid: uuid::Uuid = project_id
            .parse()
            .context("terraform state: project id is not a uuid")?;
        let scoped =
            Self::destination_state_id(&destination.environment, project_id, &destination.name);
        let scope = sqlx::query!(
            r#"
                WITH history AS (
                    SELECT EXISTS (
                        SELECT 1
                        FROM release_states rs
                        JOIN destinations d ON d.id = rs.destination_id
                        WHERE rs.project_id = $1
                          AND d.organisation = $2
                          AND d.name = $3
                          AND rs.completed_at IS NOT NULL
                          AND rs.completed_at < $4
                    ) AS shared
                )
                SELECT shared AS "shared!",
                       CASE WHEN shared THEN TRUE
                            ELSE terraform_legacy_locator_available($5) END AS "allowed!"
                FROM history
            "#,
            project_uuid,
            destination.organisation,
            destination.name,
            binding.bound_at,
            scoped,
        )
        .fetch_one(&self.db)
        .await
        .context("check for releases under the shared state id")?;

        if scope.shared {
            anyhow::bail!(
                "destination '{}' released this project into environment '{}' while its terraform \
                 state was shared under '{legacy}', which now belongs to destination '{}'. A fresh \
                 state here would plan to re-create what already exists (understory-io/forest#285). \
                 Move this destination's resources into their own state by hand first.",
                destination.name,
                destination.environment,
                binding.destination,
            );
        }

        legacy_result(scope.allowed, scoped)
    }

    pub async fn lookup_state_id(
        &self,
        organisation: &str,
        environment: &str,
        project_id: &str,
        destination: Option<&str>,
    ) -> Result<String, StateLookupError> {
        let legacy = Self::legacy_state_id(environment, project_id);
        let internal = |e: sqlx::Error| StateLookupError::Internal(e.into());

        let owner = sqlx::query_scalar!(
            r#"SELECT destination FROM terraform_state_bindings WHERE state_id = $1"#,
            legacy,
        )
        .fetch_optional(&self.db)
        .await
        .map_err(internal)?;

        let candidates = sqlx::query_scalar!(
            r#"
                SELECT name FROM destinations
                WHERE organisation = $1 AND environment = $2
                  AND type_organisation = 'forest' AND type_name = 'terraform'
                ORDER BY name
            "#,
            organisation,
            environment,
        )
        .fetch_all(&self.db)
        .await
        .map_err(internal)?;

        let destination = match destination {
            Some(asked) if candidates.iter().any(|c| c == asked) => asked.to_string(),
            Some(asked) => {
                return Err(StateLookupError::NotFound(format!(
                    "no forest/terraform@1 destination '{asked}' in environment '{environment}' (have: {})",
                    list_or_none(&candidates)
                )));
            }
            None => match candidates.as_slice() {
                [only] => only.clone(),
                [] if self
                    .exists(&legacy)
                    .await
                    .map_err(StateLookupError::Internal)? =>
                {
                    return Ok(legacy);
                }
                [] => {
                    return Err(StateLookupError::NotFound(format!(
                        "environment '{environment}' has no forest/terraform@1 destination"
                    )));
                }
                _ if owner.is_none()
                    && self
                        .exists(&legacy)
                        .await
                        .map_err(StateLookupError::Internal)? =>
                {
                    return Ok(legacy);
                }
                many => {
                    return Err(StateLookupError::Invalid(format!(
                        "environment '{environment}' has several terraform destinations; name one with --destination ({})",
                        many.join(", ")
                    )));
                }
            },
        };

        Ok(match owner {
            None => legacy,
            Some(owner) if owner == destination => legacy,
            Some(_) => Self::destination_state_id(environment, project_id, &destination),
        })
    }

    async fn exists(&self, state_id: &str) -> anyhow::Result<bool> {
        sqlx::query_scalar!(
            r#"
                SELECT CASE WHEN terraform_legacy_locator_available($1)
                            THEN EXISTS (SELECT 1 FROM terraform_states WHERE state_id = $1)
                              OR EXISTS (SELECT 1 FROM terraform_state_locks WHERE state_id = $1)
                            ELSE TRUE END AS "exists!"
            "#,
            state_id,
        )
        .fetch_one(&self.db)
        .await
        .context("check for terraform state")
    }

    pub async fn version(
        &self,
        state_id: &str,
        version: i64,
    ) -> anyhow::Result<Option<(i64, chrono::DateTime<chrono::Utc>, String)>> {
        Self::version_in(&mut *self.db.acquire().await?, state_id, version).await
    }

    async fn version_in(
        conn: &mut sqlx::PgConnection,
        state_id: &str,
        version: i64,
    ) -> anyhow::Result<Option<(i64, chrono::DateTime<chrono::Utc>, String)>> {
        let row = sqlx::query!(
            r#"
                WITH fence AS MATERIALIZED (SELECT terraform_legacy_locator_available($1) AS allowed)
                SELECT fence.allowed AS "allowed!", v.id AS "id?", v.created_at AS "created_at?",
                       v.content AS "content?"
                FROM fence
                LEFT JOIN LATERAL (
                    SELECT id, created_at, content
                    FROM terraform_states
                    WHERE fence.allowed AND state_id = $1 AND ($2::BIGINT = 0 OR id = $2)
                    ORDER BY id DESC
                    LIMIT 1
                ) v ON TRUE
            "#,
            state_id,
            version,
        )
        .fetch_one(conn)
        .await
        .context("read terraform state version")?;
        legacy_result(
            row.allowed,
            row.id
                .zip(row.created_at)
                .zip(row.content)
                .map(|((id, created_at), content)| (id, created_at, content)),
        )
    }

    pub async fn versions(
        &self,
        state_id: &str,
        limit: i64,
    ) -> anyhow::Result<Vec<(i64, chrono::DateTime<chrono::Utc>, i64)>> {
        let rows = sqlx::query!(
            r#"
                WITH fence AS MATERIALIZED (SELECT terraform_legacy_locator_available($1) AS allowed)
                SELECT fence.allowed AS "allowed!", v.id AS "id?", v.created_at AS "created_at?", v.size
                FROM fence
                LEFT JOIN LATERAL (
                    SELECT id, created_at, octet_length(content)::BIGINT AS size
                    FROM terraform_states
                    WHERE fence.allowed AND state_id = $1
                    ORDER BY id DESC
                    LIMIT $2
                ) v ON TRUE
                ORDER BY v.id DESC
            "#,
            state_id,
            limit,
        )
        .fetch_all(&self.db)
        .await
        .context("list terraform state versions")?;
        if rows.first().is_some_and(|r| !r.allowed) {
            return Err(ProtectedStateHeld.into());
        }
        Ok(rows
            .into_iter()
            .filter_map(|r| Some((r.id?, r.created_at?, r.size?)))
            .collect())
    }

    pub fn legacy_state_id(environment: &str, project_id: &str) -> String {
        format!("{environment}.{project_id}")
    }

    pub fn destination_state_id(environment: &str, project_id: &str, destination: &str) -> String {
        use sha2::Digest as _;

        let mut slug = String::with_capacity(destination.len());
        for c in destination.chars() {
            if c.is_ascii_alphanumeric() {
                slug.push(c.to_ascii_lowercase());
            } else if !slug.ends_with('-') {
                slug.push('-');
            }
        }
        let slug: String = slug.trim_matches('-').chars().take(40).collect();
        let hash = hex::encode(sha2::Sha256::digest(destination.as_bytes()));

        format!("{environment}.{project_id}.{slug}-{}", &hash[..12])
    }

    pub fn in_process_credential(
        &self,
        state_id: &str,
        destination: &Destination,
        release_id: uuid::Uuid,
    ) -> String {
        self.key.issue(
            state_id,
            Scope::ReadWrite,
            &terraform_locks::in_process_principal(
                release_id,
                crate::replicas::replica_name(),
                destination,
            ),
            terraform_credentials::RUNNER_TTL,
        )
    }

    /// Valid for the run like the in-process credential; the fence, not the
    /// expiry, is what stops a holder that lost its lease.
    pub fn job_credential(&self, state_id: &str, job: &JobScope) -> String {
        self.key.issue(
            state_id,
            Scope::ReadWrite,
            &job.principal(),
            terraform_credentials::RUNNER_TTL,
        )
    }

    pub fn runner_credential(
        &self,
        state_id: &str,
        release_id: uuid::Uuid,
        runner_id: &str,
    ) -> String {
        self.key.issue(
            state_id,
            Scope::ReadWrite,
            &terraform_locks::runner_principal(release_id, runner_id),
            terraform_credentials::RUNNER_TTL,
        )
    }

    pub fn operator_credential(
        &self,
        state_id: &str,
        scope: Scope,
        principal: &str,
        ttl: std::time::Duration,
    ) -> (String, u64) {
        self.key.issue_with_expiry(
            state_id,
            scope,
            principal,
            ttl.min(terraform_credentials::MAX_OPERATOR_TTL),
        )
    }

    pub fn addresses(&self, state_id: &str) -> (String, String, String) {
        Self::addresses_at(&self.external_url, state_id)
    }

    pub(crate) fn addresses_at(host: &str, state_id: &str) -> (String, String, String) {
        let base = format!("{}/{state_id}", host.trim_end_matches('/'));
        (
            base.clone(),
            format!("{base}/lock"),
            format!("{base}/unlock"),
        )
    }

    fn verify(&self, state_id: &str, headers: &http::HeaderMap) -> Result<Verified, Rejection> {
        let password =
            terraform_credentials::basic_auth_password(headers.get(http::header::AUTHORIZATION))
                .ok_or(Rejection::Malformed)?;
        self.key.verify(state_id, &password)
    }

    pub async fn current_lock(&self, state_id: &str) -> anyhow::Result<Option<StateLock>> {
        let row = sqlx::query!(
            r#"
                WITH fence AS MATERIALIZED (SELECT terraform_legacy_locator_available($1) AS allowed)
                SELECT fence.allowed AS "allowed!",
                       CASE WHEN l.state_id IS NOT NULL THEN ROW(
                           l.state_id, l.lock_id, l.operation, l.who, l.info, l.tf_version,
                           l.tf_created, l.path, l.acquired_at
                       ) END AS "lock?: LockColumns",
                       l.principal AS "principal?", l.release_id AS "release_id?", l.replica AS "replica?"
                FROM fence
                LEFT JOIN terraform_state_locks l ON fence.allowed AND l.state_id = $1
            "#,
            state_id,
        )
        .fetch_one(&self.db)
        .await
        .context("read terraform state lock")?;
        legacy_result(
            row.allowed,
            row.lock.map(
                |(
                    state_id,
                    lock_id,
                    operation,
                    who,
                    info,
                    tf_version,
                    tf_created,
                    path,
                    acquired_at,
                )| StateLock {
                    state_id,
                    lock_id,
                    operation,
                    who,
                    info,
                    tf_version,
                    tf_created,
                    path,
                    principal: row.principal,
                    release_id: row.release_id,
                    replica: row.replica,
                    acquired_at,
                },
            ),
        )
    }

    pub async fn force_unlock(&self, state_id: &str) -> anyhow::Result<Option<String>> {
        let removed = self.remove_lock(state_id, None).await?;
        if removed.is_none()
            && self
                .current_lock(state_id)
                .await?
                .is_some_and(|lock| lock.operation == INTAKE_OPERATION)
        {
            return Err(IntakeHeld.into());
        }
        Ok(removed)
    }

    async fn remove_lock(
        &self,
        state_id: &str,
        lock_id: Option<&str>,
    ) -> anyhow::Result<Option<String>> {
        let row = sqlx::query!(
            r#"
                WITH fence AS MATERIALIZED (SELECT terraform_legacy_locator_available($1) AS allowed),
                removed AS (
                    DELETE FROM terraform_state_locks
                    USING fence
                    WHERE fence.allowed AND state_id = $1 AND ($2::TEXT IS NULL OR lock_id = $2)
                      AND operation <> 'native-preview'
                    RETURNING lock_id
                )
                SELECT fence.allowed AS "allowed!", removed.lock_id AS "lock_id?"
                FROM fence LEFT JOIN removed ON TRUE
            "#,
            state_id,
            lock_id,
        )
        .fetch_one(&self.db)
        .await
        .context("remove terraform state lock")?;
        legacy_result(row.allowed, row.lock_id)
    }

    pub async fn release_locks_held_by(
        &self,
        release_id: uuid::Uuid,
    ) -> anyhow::Result<Vec<(String, String)>> {
        let released = sqlx::query_as::<_, (String, String)>(
            "DELETE FROM terraform_state_locks
             WHERE release_id = $1 AND principal LIKE 'release:%' AND replica = $2
               AND terraform_legacy_locator_available(state_id)
             RETURNING state_id, lock_id",
        )
        .bind(release_id)
        .bind(crate::replicas::replica_name())
        .fetch_all(&self.db)
        .await
        .context("release terraform state locks held by release")?;

        for (state_id, lock_id) in &released {
            tracing::warn!(
                %release_id,
                state_id,
                lock_id,
                "released the terraform state lock of an in-process release whose terraform has exited"
            );
        }
        Ok(released)
    }

    pub async fn check_stale_lock(
        &self,
        state_id: &str,
        release: &ReleaseItem,
    ) -> anyhow::Result<StaleLockCheck> {
        let Some(lock) = self.current_lock(state_id).await? else {
            return Ok(StaleLockCheck::Unlocked);
        };
        if lock.release_id == Some(release.id) {
            return Ok(StaleLockCheck::HeldByThisRelease);
        }

        let owner = match lock.holder_kind() {
            Holder::InProcessRelease {
                release_id,
                replica,
            } => {
                let status = sqlx::query_scalar!(
                    r#"SELECT status FROM release_states WHERE release_id = $1"#,
                    release_id,
                )
                .fetch_optional(&self.db)
                .await
                .context("read the status of the release holding the lock")?;
                let replica_liveness = match replica.as_deref() {
                    Some(name) => {
                        crate::replicas::liveness(&self.db, name, self.replica_gone_after).await?
                    }
                    None => crate::replicas::Liveness::Gone,
                };
                OwnerState::InProcessRelease {
                    release_id,
                    status,
                    replica,
                    replica_liveness,
                }
            }
            Holder::RunnerRelease { .. } => OwnerState::RunnerRelease,
            Holder::Job { job_id, fence, .. } => {
                let job = sqlx::query!(
                    r#"SELECT state, fence,
                              COALESCE(leased_until, '-infinity')
                                  + make_interval(secs => $2::double precision) < now()
                                  AS "lease_over!"
                       FROM release_jobs WHERE id = $1"#,
                    job_id,
                    release_jobs::EXPIRY_GRACE.as_secs_f64(),
                )
                .fetch_optional(&self.db)
                .await
                .context("read the release job holding the lock")?
                .map(|r| JobRecord {
                    state: r.state,
                    fence: r.fence,
                    lease_over: r.lease_over,
                });
                OwnerState::Job { job_id, fence, job }
            }
            Holder::Operator { .. } => OwnerState::Operator,
            Holder::Legacy => {
                let other_release_active = sqlx::query_scalar!(
                    r#"
                        SELECT EXISTS (
                            SELECT 1 FROM release_states
                            WHERE destination_id = $1
                              AND release_id <> $2
                              AND status IN ('ASSIGNED', 'RUNNING')
                        ) AS "exists!"
                    "#,
                    release.destination_id,
                    release.id,
                )
                .fetch_one(&self.db)
                .await
                .context("check for other running releases on the destination")?;
                OwnerState::Legacy {
                    other_release_active,
                }
            }
        };

        match terraform_locks::decide(&lock, &owner, chrono::Utc::now(), self.stale_lock_after) {
            StaleLockDecision::Keep(reason) => Ok(StaleLockCheck::Kept { lock, reason }),
            StaleLockDecision::Release(reason) => {
                if self
                    .remove_lock(state_id, Some(&lock.lock_id))
                    .await?
                    .is_none()
                {
                    return Ok(StaleLockCheck::Kept {
                        lock,
                        reason: "the lock changed hands while it was being checked".into(),
                    });
                }
                tracing::warn!(
                    state_id,
                    lock_id = %lock.lock_id,
                    holder = %lock.holder(),
                    release_id = %release.id,
                    reason,
                    "released a stale terraform state lock before running terraform"
                );
                Ok(StaleLockCheck::Released { lock, reason })
            }
        }
    }

    async fn get_lock(&self, project_id: &str) -> anyhow::Result<Option<String>> {
        let row = sqlx::query!(
            r#"
                WITH fence AS MATERIALIZED (SELECT terraform_legacy_locator_available($1) AS allowed)
                SELECT fence.allowed AS "allowed!", l.lock_id AS "lock_id?"
                FROM fence
                LEFT JOIN terraform_state_locks l ON fence.allowed AND l.state_id = $1
            "#,
            project_id,
        )
        .fetch_one(&self.db)
        .await
        .context("read terraform state lock id")?;
        legacy_result(row.allowed, row.lock_id)
    }

    async fn attempt_lock(
        &self,
        project_id: String,
        info: &LockInfo,
        verified: &Verified,
    ) -> anyhow::Result<LockState> {
        let mut tx = self.db.begin().await.context("begin lock tx")?;
        let outcome = Self::lock_in(&mut tx, &project_id, info, verified).await?;
        tx.commit().await.context("commit lock tx")?;
        Ok(outcome)
    }

    async fn lock_in(
        tx: &mut sqlx::PgConnection,
        project_id: &str,
        info: &LockInfo,
        verified: &Verified,
    ) -> anyhow::Result<LockState> {
        let principal = verified.principal.as_str();
        let lock_id = info.id.as_str();
        let holder = Holder::parse(Some(principal));
        let release_id = holder.release_id();
        let replica = holder.replica().map(str::to_string);
        if let Some(job) = job_scope(principal) {
            let authority = if info.operation == INTAKE_OPERATION || verified.head.is_some() {
                job.check_leased(tx).await
            } else {
                job.check(tx).await
            };
            match authority {
                Ok(()) => {}
                Err(e) if release_jobs::is_fenced(&e) => return Ok(LockState::Fenced),
                Err(e) => return Err(e),
            }
        } else if verified.head.is_some() {
            return Ok(LockState::Fenced);
        }

        let row = sqlx::query!(
            r#"
                WITH fence AS MATERIALIZED (SELECT terraform_legacy_locator_available($1) AS allowed)
                SELECT fence.allowed AS "allowed!", l.matches AS "matches?"
                FROM fence
                LEFT JOIN LATERAL (
                    SELECT lock_id = $2 AND ($3::TEXT IS NULL OR principal IS NOT DISTINCT FROM $3) AS matches
                    FROM terraform_state_locks
                    WHERE fence.allowed AND state_id = $1
                    FOR UPDATE
                ) l ON TRUE
            "#,
            project_id,
            lock_id,
            verified.scope.required_owner(principal),
        )
        .fetch_one(&mut *tx)
        .await
        .context("select state lock for update")?;
        let existing = legacy_result(row.allowed, row.matches)?;

        let outcome = match existing {
            Some(true) => LockState::Held,
            Some(false) => LockState::Wait,
            None => {
                sqlx::query!(
                    r#"
                        INSERT INTO terraform_state_locks (
                            state_id, lock_id, operation, who, info, tf_version, tf_created,
                            path, principal, release_id, replica
                        )
                        VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)
                    "#,
                    project_id,
                    lock_id,
                    info.operation,
                    info.who,
                    info.info,
                    info.version,
                    info.created,
                    info.path,
                    principal,
                    release_id,
                    replica,
                )
                .execute(&mut *tx)
                .await
                .context("insert state lock")?;
                LockState::Held
            }
        };

        if let (LockState::Held, Some(head)) = (&outcome, &verified.head) {
            // A new READ COMMITTED statement sees the latest write after
            // acquiring the lock, including writes done while the child started.
            let matches: Option<bool> = sqlx::query_scalar(
                "SELECT id=$2 AND encode(sha256(convert_to(content, 'UTF8')), 'hex')=$3
                 FROM terraform_states WHERE state_id=$1 ORDER BY id DESC LIMIT 1",
            )
            .bind(project_id)
            .bind(head.version)
            .bind(&head.sha256)
            .fetch_optional(&mut *tx)
            .await?;
            if matches != Some(true) {
                // Return an error, not a conflict outcome: roll back the insert.
                return Err(ProposalHeadChanged.into());
            }
        }
        if info.operation == INTAKE_OPERATION {
            let job = job_scope(principal).context("intake needs a release job")?;
            Intake::check_deadline(tx, &job).await?;
        }
        Ok(outcome)
    }

    // Operator uploads do not bind locators. Only an explicitly project-owned
    // route may make that first claim, under its preview lock. Never reassign
    // a locator or infer ownership from a matching environment name.
    async fn bind_seed(
        conn: &mut sqlx::PgConnection,
        intake: &Intake,
        stage: impl FnOnce(&str, &str) -> anyhow::Result<()>,
    ) -> anyhow::Result<()> {
        let (version, _, snapshot) = Self::version_in(conn, &intake.state_id, 0)
            .await?
            .context("missing preview seed")?;
        anyhow::ensure!(version == intake.version, "intake state version changed");
        // scope_for_execution deliberately strips routing metadata. Use the
        // release's actual destination row and hold its owner through commit.
        sqlx::query(
            "INSERT INTO terraform_state_bindings(state_id,organisation,destination)
             SELECT $1,d.organisation,d.name FROM release_states r
             JOIN destinations d ON d.id=r.destination_id
             WHERE r.release_id=$2 AND d.organisation=$3 AND d.name=$4
               AND d.environment || '.' || r.project_id::text = $1
               AND d.metadata->>'forest_release_project_id'=r.project_id::text
               AND d.type_organisation='forest' AND d.type_name='terraform' AND d.type_version=1
             FOR SHARE OF r,d
             ON CONFLICT(state_id) DO NOTHING",
        )
        .bind(&intake.state_id)
        .bind(intake.release)
        .bind(&intake.organisation)
        .bind(&intake.destination)
        .execute(&mut *conn)
        .await?;
        Self::require_plaintext(
            conn,
            &intake.state_id,
            &intake.organisation,
            &intake.destination,
        )
        .await?;
        stage(&intake.state_id, &snapshot)
    }

    // Subsequent checks must never recreate a missing binding.
    async fn require_plaintext(
        conn: &mut sqlx::PgConnection,
        state_id: &str,
        organisation: &str,
        destination: &str,
    ) -> anyhow::Result<()> {
        require_legacy(&mut *conn, state_id).await?;
        sqlx::query(
            "SELECT 1 FROM terraform_state_bindings
             WHERE state_id=$1 AND organisation=$2 AND destination=$3 FOR SHARE",
        )
        .bind(state_id)
        .bind(organisation)
        .bind(destination)
        .fetch_optional(&mut *conn)
        .await?
        .context("missing plaintext pilot binding")?;
        Ok(())
    }

    // Same lock as the ordinary backend. A missing lock is *not* success for an
    // intake: the exact owner must still protect the original version.
    async fn check_intake_lock(
        conn: &mut sqlx::PgConnection,
        job: &JobScope,
        intake: &Intake,
    ) -> anyhow::Result<()> {
        Self::require_plaintext(
            conn,
            &intake.state_id,
            &intake.organisation,
            &intake.destination,
        )
        .await?;
        sqlx::query_scalar::<_, String>(
            "SELECT lock_id FROM terraform_state_locks
             WHERE state_id=$1 AND lock_id=$2 AND principal=$3 AND operation='native-preview'
             FOR SHARE NOWAIT",
        )
        .bind(&intake.state_id)
        .bind(&intake.lock_id)
        .bind(job.principal())
        .fetch_optional(&mut *conn)
        .await?
        .context("intake no longer owns the state lock")?;
        let head: Option<i64> = sqlx::query_scalar(
            "SELECT id FROM terraform_states WHERE state_id=$1 ORDER BY id DESC LIMIT 1",
        )
        .bind(&intake.state_id)
        .fetch_optional(conn)
        .await?;
        anyhow::ensure!(head == Some(intake.version), "intake state version changed");
        Ok(())
    }

    async fn attempt_unlock(
        &self,
        project_id: String,
        lock_id: &str,
        verified: &Verified,
    ) -> anyhow::Result<UnlockState> {
        let principal = verified.principal.as_str();
        let mut tx = self.db.begin().await.context("begin unlock tx")?;
        if let Some(job) = job_scope(principal) {
            match job.check(&mut tx).await {
                Ok(()) => {}
                Err(e) if release_jobs::is_fenced(&e) => return Ok(UnlockState::Fenced),
                Err(e) => return Err(e),
            }
        }

        let row = sqlx::query!(
            r#"
                WITH fence AS MATERIALIZED (SELECT terraform_legacy_locator_available($1) AS allowed),
                removed AS (
                    DELETE FROM terraform_state_locks
                    USING fence
                    WHERE fence.allowed AND state_id = $1 AND lock_id = $2
                      AND operation <> 'native-preview'
                      AND ($3::TEXT IS NULL OR principal = $3)
                    RETURNING 1
                )
                SELECT fence.allowed AS "allowed!", EXISTS (SELECT 1 FROM removed) AS "deleted!"
                FROM fence
            "#,
            project_id,
            lock_id,
            verified.scope.required_owner(principal),
        )
        .fetch_one(&mut *tx)
        .await
        .context("delete state lock")?;
        let deleted = legacy_result(row.allowed, row.deleted)?;

        let held_by_other = !deleted
            && sqlx::query_scalar!(
                r#"SELECT 1 FROM terraform_state_locks WHERE state_id = $1"#,
                project_id,
            )
            .fetch_optional(&mut *tx)
            .await
            .context("check state lock holder")?
            .is_some();
        tx.commit().await.context("commit unlock tx")?;

        if held_by_other {
            Ok(UnlockState::NotOwnedLock)
        } else {
            Ok(UnlockState::Available)
        }
    }
}

#[derive(Debug)]
pub enum StateLookupError {
    NotFound(String),
    Invalid(String),
    Internal(anyhow::Error),
}

fn list_or_none(names: &[String]) -> String {
    if names.is_empty() {
        "none".into()
    } else {
        names.join(", ")
    }
}

#[derive(Debug)]
enum LockState {
    Held,
    Wait,
    Fenced,
}
enum UnlockState {
    Available,
    NotOwnedLock,
    Fenced,
}

/// Only a job's principal is fenced; every older principal keeps working
/// unchecked, so replicas on either side of a deploy accept each other's runs.
fn job_scope(principal: &str) -> Option<JobScope> {
    match Holder::parse(Some(principal)) {
        Holder::Job { job_id, fence, .. } => Some(JobScope { job_id, fence }),
        _ => None,
    }
}

pub trait TerraformStateStoreState {
    fn terraform_state_store(&self) -> TerraformStateStore;
}

impl TerraformStateStoreState for State {
    fn terraform_state_store(&self) -> TerraformStateStore {
        TerraformStateStore {
            db: self.db.clone(),
            key: CredentialKey::from_secrets(
                self.config.terraform_state_signing_key.as_deref(),
                &self.config.access_token_secret_key,
            ),
            stale_lock_after: self.config.terraform_stale_lock_after,
            replica_gone_after: self.config.replica_gone_after,

            external_url: self.config.terraform_external_host.clone(),
        }
    }
}

pub struct TerraformV1Server {
    state: State,
    host: SocketAddr,
}

impl TerraformV1Server {
    pub async fn serve(&self, cancel: CancellationToken) -> anyhow::Result<()> {
        let router = Self::router(self.state.clone());

        let listener = TcpListener::bind(self.host).await?;

        tracing::info!(host = %self.host, "starting terraform v1 server");

        axum::serve(listener, router.into_make_service())
            .with_graceful_shutdown(async move {
                cancel.cancelled().await;
            })
            .await
            .context("terraform v1 server")?;

        Ok(())
    }

    pub fn router(state: State) -> axum::Router {
        axum::Router::new()
            .route(
                "/{state_id}",
                get(Self::get_state).post(Self::post_state).layer(
                    axum::extract::DefaultBodyLimit::max(forest_models::MAX_TERRAFORM_STATE_BYTES),
                ),
            )
            .route("/{state_id}/lock", post(Self::lock_state))
            .route("/{state_id}/unlock", post(Self::unlock_state))
            .layer(TraceLayer::new_for_http().on_request(
                |req: &axum::http::Request<_>, _span: &Span| {
                    tracing::info!(method = %req.method(), "terraform v1 request");
                },
            ))
            .with_state(state)
    }

    fn authorise(
        state: &State,
        state_id: &str,
        headers: &http::HeaderMap,
        operation: Operation,
    ) -> Result<Verified, ApiError> {
        let verified = match state.terraform_state_store().verify(state_id, headers) {
            Ok(v) => v,
            Err(rejection) => {
                tracing::warn!(
                    state_id,
                    ?operation,
                    ?rejection,
                    "terraform state request refused: no valid credential for this state"
                );
                return Err(ApiError::Unauthorized);
            }
        };

        if !verified.scope.allows(operation) {
            tracing::warn!(
                state_id,
                ?operation,
                principal = %verified.principal,
                "terraform state request refused: insufficient scope"
            );
            return Err(ApiError::Forbidden);
        }

        tracing::info!(
            state_id,
            ?operation,
            principal = %verified.principal,
            "terraform state request"
        );
        Ok(verified)
    }

    async fn protected_request<'a>(
        state: &'a State,
        state_id: &str,
    ) -> Result<Option<forest_features::commands::write_terraform_state::StateRequest<'a>>, ApiError>
    {
        let Some(service) = state.protected_state() else {
            return Ok(None);
        };
        service
            .resolve(state_id)
            .await
            .map_err(|error| ApiError::Protected(error.into()))
    }

    async fn get_state(
        AState(state): AState<State>,
        Path(state_id): Path<String>,
        headers: http::HeaderMap,
    ) -> Result<axum::response::Response, ApiError> {
        if let Some(request) = Self::protected_request(&state, &state_id).await? {
            return request
                .http_get(&headers)
                .await
                .map_err(ApiError::Protected);
        }
        Self::authorise(&state, &state_id, &headers, Operation::Get)?;

        let content = match state.terraform_state_store().get(&state_id).await {
            Ok(content) => content,
            Err(error) if error.is::<ProtectedStateHeld>() => {
                return Err(ApiError::protected_held());
            }
            Err(_) => {
                tracing::info!(state_id, "failed to request state");
                return Err(ApiError::BadRequest);
            }
        };

        let Some(content) = content else {
            tracing::info!(state_id, "no terraform state found");
            return Err(ApiError::NotFound);
        };

        Ok(content.into_response())
    }

    async fn post_state(
        AState(state): AState<State>,
        Path(state_id): Path<String>,
        request: Request,
    ) -> Result<axum::response::Response, ApiError> {
        if let Some(protected) = Self::protected_request(&state, &state_id).await? {
            return protected
                .http_post(request)
                .await
                .map_err(ApiError::Protected);
        }
        let Query(req) = match Query::<LockRequest>::try_from_uri(request.uri()) {
            Ok(query) => query,
            Err(error) => return Ok(error.into_response()),
        };
        let (body, headers) = match legacy_body::<String>(request).await {
            Ok(extracted) => extracted,
            Err(response) => return Ok(response),
        };
        let verified = Self::authorise(&state, &state_id, &headers, Operation::Write)?;

        if let Err(e) = state
            .terraform_state_store()
            .add(&state_id, &req.lock_id, &body, &verified.principal)
            .await
        {
            if e.is::<ProtectedStateHeld>() {
                return Err(ApiError::protected_held());
            }
            if release_jobs::is_fenced(&e) {
                tracing::warn!(state_id, principal = %verified.principal, "terraform state write refused: {e}");
                return Err(ApiError::Conflict);
            }
            tracing::error!("failed to save state: {e:#}");
            return Err(ApiError::InternalServerError);
        }

        Ok(StatusCode::OK.into_response())
    }

    async fn lock_state(
        AState(state): AState<State>,
        Path(state_id): Path<String>,
        request: Request,
    ) -> Result<axum::response::Response, ApiError> {
        if let Some(protected) = Self::protected_request(&state, &state_id).await? {
            return protected
                .http_lock(request)
                .await
                .map_err(ApiError::Protected);
        }
        let (body, headers) = match legacy_body::<Bytes>(request).await {
            Ok(extracted) => extracted,
            Err(response) => return Ok(response),
        };
        Self::legacy_lock(&state, state_id, &headers, &body).await
    }

    async fn legacy_lock(
        state: &State,
        state_id: String,
        headers: &http::HeaderMap,
        body: &[u8],
    ) -> Result<axum::response::Response, ApiError> {
        let verified = Self::authorise(state, &state_id, headers, Operation::Lock)?;
        let info: LockInfo = serde_json::from_slice(body).map_err(|_| ApiError::BadRequest)?;
        if info.id.is_empty() || info.operation == INTAKE_OPERATION {
            return Err(ApiError::BadRequest);
        }
        tracing::info!(
            lock_id = info.id,
            state_id,
            operation = info.operation,
            who = info.who,
            principal = %verified.principal,
            "locking state"
        );

        let store = state.terraform_state_store();
        let lock = match store.attempt_lock(state_id.clone(), &info, &verified).await {
            Ok(lock) => lock,
            Err(error) if error.is::<ProtectedStateHeld>() => {
                return Err(ApiError::protected_held());
            }
            Err(error) if error.is::<ProposalHeadChanged>() => return Err(ApiError::Locked),
            Err(e) => {
                tracing::warn!("failed to lock state: {e:#}");
                return Err(ApiError::InternalServerError);
            }
        };

        match lock {
            LockState::Held => Ok(StatusCode::OK.into_response()),
            LockState::Fenced => {
                tracing::warn!(
                    state_id,
                    principal = %verified.principal,
                    "terraform state lock refused: the release job no longer holds its lease"
                );
                Err(ApiError::Locked)
            }
            LockState::Wait => {
                let holder = store.current_lock(&state_id).await.ok().flatten();
                let body = match holder {
                    Some(holder) => {
                        tracing::info!(
                            state_id,
                            requested_by = %verified.principal,
                            "terraform state is locked: {}",
                            holder.describe()
                        );
                        holder.conflict_info()
                    }
                    None => LockInfo {
                        created: chrono::Utc::now().to_rfc3339(),
                        ..LockInfo::default()
                    },
                };
                Ok((StatusCode::CONFLICT, Json(body)).into_response())
            }
        }
    }

    async fn unlock_state(
        AState(state): AState<State>,
        Path(state_id): Path<String>,
        request: Request,
    ) -> Result<axum::response::Response, ApiError> {
        if let Some(protected) = Self::protected_request(&state, &state_id).await? {
            return protected
                .http_unlock(request)
                .await
                .map_err(ApiError::Protected);
        }
        let (body, headers) = match legacy_body::<Bytes>(request).await {
            Ok(extracted) => extracted,
            Err(response) => return Ok(response),
        };
        let verified = Self::authorise(&state, &state_id, &headers, Operation::Unlock)?;
        let req = LockRequest::parse(&body)?;
        tracing::info!(lock_id = req.lock_id, state_id, "unlocking state");

        let lock = match state
            .terraform_state_store()
            .attempt_unlock(state_id, &req.lock_id, &verified)
            .await
        {
            Ok(lock) => lock,
            Err(error) if error.is::<ProtectedStateHeld>() => {
                return Err(ApiError::protected_held());
            }
            Err(_) => {
                tracing::warn!("failed to unlock state");
                return Err(ApiError::InternalServerError);
            }
        };

        match lock {
            UnlockState::Available => Ok(StatusCode::OK.into_response()),
            UnlockState::NotOwnedLock if verified.scope == Scope::Plan => Err(ApiError::Forbidden),
            UnlockState::NotOwnedLock => Err(ApiError::BadRequest),
            UnlockState::Fenced => Err(ApiError::Conflict),
        }
    }
}

async fn legacy_body<T: FromRequest<()>>(
    request: Request,
) -> Result<(T, http::HeaderMap), axum::response::Response> {
    let (mut parts, body) = request.into_parts();
    let headers = std::mem::take(&mut parts.headers);
    T::from_request(Request::from_parts(parts, body), &())
        .await
        .map(|body| (body, headers))
        .map_err(IntoResponse::into_response)
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct LockRequest {
    #[serde(alias = "ID")]
    lock_id: String,
}

impl LockRequest {
    fn parse(body: &[u8]) -> Result<Self, ApiError> {
        serde_json::from_slice(body).map_err(|_| ApiError::BadRequest)
    }
}

struct StatePath {}

pub enum ApiError {
    BadRequest,
    NotFound,
    InternalServerError,
    Unauthorized,
    Forbidden,
    Conflict,
    Locked,
    Protected(forest_features::commands::write_terraform_state::http::HttpStateError),
}

impl ApiError {
    fn protected_held() -> Self {
        Self::Protected(
            forest_features::commands::write_terraform_state::http::HttpStateError::Held,
        )
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> axum::response::Response {
        match self {
            ApiError::Protected(error) => return error.into_response(),
            ApiError::BadRequest => (StatusCode::BAD_REQUEST, "invalid request"),
            ApiError::NotFound => (StatusCode::NOT_FOUND, "found no plan"),
            ApiError::InternalServerError => {
                (StatusCode::INTERNAL_SERVER_ERROR, "internal server error")
            }
            ApiError::Unauthorized => {
                return (
                    StatusCode::UNAUTHORIZED,
                    [(
                        http::header::WWW_AUTHENTICATE,
                        "Basic realm=\"forest-terraform-v1\"",
                    )],
                    "a credential for this state is required",
                )
                    .into_response();
            }
            ApiError::Forbidden => (
                StatusCode::FORBIDDEN,
                "credential does not allow this operation",
            ),
            ApiError::Conflict => (
                StatusCode::CONFLICT,
                "this credential's release job no longer holds its lease",
            ),
            ApiError::Locked => (
                StatusCode::LOCKED,
                "this credential's release job no longer holds its lease",
            ),
        }
        .into_response()
    }
}

impl Component for TerraformV1Server {
    fn info(&self) -> ComponentInfo {
        "forest-server/terraform-v1-server".into()
    }

    async fn run(&self, cancellation_token: CancellationToken) -> Result<(), MadError> {
        self.serve(cancellation_token).await?;

        Ok(())
    }
}

pub trait TerraformV1ServerState {
    fn terraform_v1_server(&self, host: SocketAddr) -> TerraformV1Server;
}

impl TerraformV1ServerState for State {
    fn terraform_v1_server(&self, host: SocketAddr) -> TerraformV1Server {
        TerraformV1Server {
            state: self.clone(),
            host,
        }
    }
}

const INTAKE_OPERATION: &str = "native-preview";

#[derive(Debug, thiserror::Error)]
#[error("intake_teardown_pending: fence the worker and confirm cleanup before recovery")]
pub(crate) struct IntakeHeld;

/// Only the local, fenced intake job constructs this. No state or plan bytes.
pub struct Intake {
    state_id: String,
    lock_id: String,
    version: i64,
    organisation: String,
    destination: String,
    release: uuid::Uuid,
    git_sha: String,
    policy_sha256: String,
    cleared_until: chrono::DateTime<chrono::Utc>,
    grants: Vec<reader::Grant>,
    pub(crate) report: String,
}

impl Intake {
    pub(crate) async fn check(
        &self,
        conn: &mut sqlx::PgConnection,
        job: &JobScope,
    ) -> anyhow::Result<()> {
        let admitted_until =
            crate::services::release_registry::check_live_intake(conn, self.release).await?;
        anyhow::ensure!(
            self.cleared_until <= admitted_until,
            "intake clearance shortened"
        );
        self.check_authority(conn, job).await?;
        crate::secrets::check_reader_grants(conn, &self.organisation, &self.grants).await?;
        anyhow::ensure!(
            self.cleared_until > chrono::Utc::now(),
            "intake clearance expired"
        );
        Self::check_deadline(conn, job).await
    }

    // Only the owner returning a completed comparison can discharge this lock.
    // A disconnected DB session, an aborted future or watchdog expiry cannot
    // establish that the job group and its private files are gone.
    pub(crate) async fn release_after_teardown(
        self,
        conn: &mut sqlx::PgConnection,
        job: &JobScope,
    ) -> anyhow::Result<()> {
        let released = sqlx::query(
            "DELETE FROM terraform_state_locks
             WHERE state_id=$1 AND lock_id=$2 AND principal=$3 AND operation='native-preview'
               AND terraform_legacy_locator_available(state_id)",
        )
        .bind(self.state_id)
        .bind(self.lock_id)
        .bind(job.principal())
        .execute(conn)
        .await?;
        anyhow::ensure!(released.rows_affected() == 1, "intake lost its state lock");
        Ok(())
    }

    async fn check_authority(
        &self,
        conn: &mut sqlx::PgConnection,
        job: &JobScope,
    ) -> anyhow::Result<()> {
        // The job row is already locked. Check the live intent and the approved
        // annotation, not a branch label supplied by the child.
        let current: Option<uuid::Uuid> = sqlx::query_scalar(
            "SELECT r.release_id FROM release_states r
             JOIN release_intents i ON i.id=r.release_intent_id AND i.artifact=r.artifact_id
             JOIN annotations a ON a.id=i.annotation_id AND a.artifact_id=i.artifact
             JOIN release_jobs j ON j.release_state_id=r.release_id
             WHERE r.release_id=$1 AND i.status='ACTIVE' AND r.mode='plan'
               AND r.status IN ('RUNNING','SUCCEEDED') AND j.id=$2 AND j.fence=$3 AND j.attempt=1
               AND i.stages->r.stage_id->>'native_intake'=$4 AND a.ref->>'commit_sha'=$5
               AND NOT EXISTS (SELECT 1 FROM annotations a2 WHERE a2.artifact_id=i.artifact AND a2.id<>a.id)
             FOR SHARE OF r,i,a"
        ).bind(self.release).bind(&job.job_id).bind(job.fence).bind(&self.policy_sha256)
            .bind(&self.git_sha).fetch_optional(&mut *conn).await?;
        anyhow::ensure!(current.is_some(), "intake authority changed");
        TerraformStateStore::check_intake_lock(conn, job, self).await
    }

    async fn fence<'a>(
        &self,
        db: &'a PgPool,
        job: &JobScope,
    ) -> anyhow::Result<sqlx::Transaction<'a, sqlx::Postgres>> {
        let mut tx = db.begin().await?;
        job.check_leased(&mut tx).await?;
        self.check(&mut tx, job).await?;
        Ok(tx)
    }

    async fn check_deadline(conn: &mut sqlx::PgConnection, job: &JobScope) -> anyhow::Result<()> {
        let live: bool = sqlx::query_scalar(
            "SELECT leased_until > clock_timestamp() FROM release_jobs WHERE id=$1",
        )
        .bind(&job.job_id)
        .fetch_one(conn)
        .await?;
        anyhow::ensure!(live, "intake lease expired");
        Ok(())
    }
}

// Leave enough lease for the next probe, a database timeout and teardown.
// A long plan can span many renewals, but may never run on an assumed renewal.
async fn check_child_lease(conn: &mut sqlx::PgConnection, job: &JobScope) -> anyhow::Result<()> {
    use release_jobs::{HEARTBEAT_EVERY, HEARTBEAT_TIMEOUT, KILL_MARGIN};
    let remaining = HEARTBEAT_EVERY + HEARTBEAT_TIMEOUT + KILL_MARGIN;
    let check = sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(SELECT 1 FROM release_jobs WHERE id=$1 AND fence=$2
         AND state='claimed' AND attempt=1
         AND leased_until > clock_timestamp() + make_interval(secs => $3))",
    )
    .bind(&job.job_id)
    .bind(job.fence)
    .bind(remaining.as_secs_f64())
    .fetch_one(conn);
    anyhow::ensure!(
        tokio::time::timeout(HEARTBEAT_TIMEOUT, check).await??,
        "intake child lost its lease"
    );
    Ok(())
}

async fn run_intake_child(
    pin: &mut sqlx::PgConnection,
    mut tx: sqlx::Transaction<'_, sqlx::Postgres>,
    job: &JobScope,
    cleared_until: chrono::DateTime<chrono::Utc>,
    mut command: tokio::process::Command,
) -> anyhow::Result<Vec<u8>> {
    check_child_lease(&mut tx, job).await?;
    crate::release_drain::ensure_not_interrupted()?;
    let deadline = child_deadline(cleared_until)?;
    let mut child = command.kill_on_drop(true).spawn()?;
    drop(command);
    let commit_by = deadline.min(tokio::time::Instant::now() + release_jobs::HEARTBEAT_TIMEOUT);
    if let Err(error) = tokio::time::timeout_at(commit_by, tx.commit())
        .await
        .map_err(anyhow::Error::from)
        .and_then(|result| result.map_err(Into::into))
    {
        child.kill().await?;
        return Err(error);
    }
    wait_for_intake_child(pin, job, deadline, &mut child).await
}

fn child_deadline(until: chrono::DateTime<chrono::Utc>) -> anyhow::Result<tokio::time::Instant> {
    let now = tokio::time::Instant::now();
    let remaining = until - chrono::Utc::now();
    anyhow::ensure!(
        remaining > chrono::Duration::zero(),
        "intake clearance expired"
    );
    Ok(now + remaining.to_std()?)
}

async fn wait_for_intake_child(
    pin: &mut sqlx::PgConnection,
    job: &JobScope,
    deadline: tokio::time::Instant,
    child: &mut tokio::process::Child,
) -> anyhow::Result<Vec<u8>> {
    use tokio::io::AsyncReadExt;
    let mut stdout = child.stdout.take();
    let mut output = Vec::new();
    let result = tokio::select! {
        biased;
        _ = tokio::time::sleep_until(deadline) => Err(anyhow::anyhow!("intake clearance expired")),
        lost = async {
            loop {
                check_child_lease(pin, job).await?;
                tokio::time::sleep(release_jobs::HEARTBEAT_EVERY).await;
            }
        } => lost,
        done = async {
            let read = async {
                if let Some(stdout) = &mut stdout {
                    stdout.read_to_end(&mut output).await?;
                }
                Ok::<_, anyhow::Error>(())
            };
            let (status, ()) = tokio::try_join!(crate::release_drain::wait_interruptible(child), read)?;
            anyhow::ensure!(status.success(), "intake command failed");
            Ok(())
        } => done,
    };
    if let Err(error) = result {
        if child.id().is_some() {
            child.kill().await?;
        }
        return Err(error);
    }
    Ok(output)
}

struct ProposalJob<'a> {
    server: &'a TerraformV1Destination,
    route: &'a Route,
    release: &'a ReleaseItem,
    job: JobScope,
    state_id: String,
    run: ProposalRun<'a>,
    report: Option<String>,
}

fn proposal_report(saved: &[SavedPlan], run: &ProposalRun<'_>) -> String {
    use std::fmt::Write as _;
    let contract = run.contract;
    let summary = match run.root {
        bootstrap::Root::Aws => {
            "AWS targeted plan. Update aws_backup_global_settings.cross_account in place; cross-account backup remains enabled."
        }
        bootstrap::Root::IamCore => {
            "IAM Core targeted plan. Create 7 inline policies and replace 7 ViewOnlyAccess attachments with ReadOnlyAccess (create before delete)."
        }
    };
    let mut report = format!(
        "{summary} No other changes. State version: {}.\nSaved plan SHA-256: {}\n",
        contract.state_version,
        saved_plans_digest(saved),
    );
    for (address, policy) in &contract.inline_policy_contracts {
        let _ = writeln!(
            report,
            "{address}: {} ({})",
            policy.role, policy.policy_sha256
        );
    }
    report
}

fn check_apply_window(
    expires: chrono::DateTime<chrono::Utc>,
    now: chrono::DateTime<chrono::Utc>,
) -> anyhow::Result<()> {
    anyhow::ensure!(
        expires - now >= chrono::Duration::minutes(30),
        "insufficient time to start bootstrap apply"
    );
    Ok(())
}

impl ProposalJob<'_> {
    async fn fence(&self) -> anyhow::Result<sqlx::Transaction<'static, sqlx::Postgres>> {
        let mut tx = self.server.tf_state.db.begin().await?;
        crate::services::release_registry::ReleaseRegistry::check_proposal(
            &mut tx,
            self.route,
            self.release,
            &self.job,
            self.run.phase.mode(),
            self.report.as_deref(),
        )
        .await?;
        TerraformStateStore::require_plaintext(
            &mut tx,
            &self.state_id,
            &self.route.organisation,
            &self.route.destination,
        )
        .await?;
        crate::secrets::check_reader_grants(
            &mut tx,
            &self.route.organisation,
            std::slice::from_ref(&self.run.grant),
        )
        .await?;
        Ok(tx)
    }

    async fn child(
        &self,
        mut cmd: tokio::process::Command,
        scope: Option<Scope>,
    ) -> anyhow::Result<Vec<u8>> {
        let mut tx = self.fence().await?;
        let expires = self.run.contract.expires_at.parse()?;
        if let Some(scope) = scope {
            let state = &self.server.tf_state;
            let password = state.key.issue_pinned(
                &self.state_id,
                scope,
                &self.job.principal(),
                self.run.contract.state_version,
                &self.run.contract.state_sha256,
            );
            proposal_backend(&mut cmd, state, &self.state_id, password);
        }
        if scope == Some(Scope::ReadWrite) {
            // Expiry gates admission, not a running mutating process. The
            // scheduler's existing drain/lease-loss signal interrupts OpenTofu
            // gracefully so it can write state and unlock before teardown.
            check_child_lease(&mut tx, &self.job).await?;
            crate::release_drain::ensure_not_interrupted()?;
            check_apply_window(expires, chrono::Utc::now())?;
            let mut child = cmd.spawn()?;
            drop(cmd);
            let fence = tx.commit().await;
            let status = crate::release_drain::wait_interruptible(&mut child).await?;
            fence?;
            anyhow::ensure!(
                status.success(),
                "bootstrap apply failed; reconcile before retry"
            );
            return Ok(Vec::new());
        }
        let mut pin = self.server.tf_state.db.acquire().await?;
        run_intake_child(&mut pin, tx, &self.job, expires, cmd).await
    }

    async fn action(&self) -> anyhow::Result<()> {
        let mut cmd = self.run.action()?;
        self.fence().await?.commit().await?;
        let scope = match self.run.phase {
            Phase::Plan => Scope::Plan,
            Phase::Apply => {
                check_apply_window(self.run.contract.expires_at.parse()?, chrono::Utc::now())?;
                release_jobs::apply_starting().await?;
                Scope::ReadWrite
            }
        };
        let purpose = format!(
            "native-proposal:{}:{}",
            self.run.phase.mode(),
            self.job.principal()
        );
        let grant = &self.run.grant;
        let secret = self
            .server
            .secrets
            .resolve_reader(&self.route.organisation, &purpose, grant)
            .await?;
        grant.inject(&mut cmd, &secret.value)?;
        drop(secret);
        self.child(cmd, Some(scope)).await?;
        Ok(())
    }

    async fn inspect(&self) -> anyhow::Result<serde_json::Value> {
        let output = self.child(self.run.show(), None).await?;
        let plan = serde_json::from_slice(&output)
            .map_err(|_| anyhow::anyhow!("invalid proposal plan JSON"))?;
        self.run.contract.check_plan(self.run.root, &plan)?;
        Ok(plan)
    }

    async fn execute(mut self) -> anyhow::Result<String> {
        let (intent, destination) = (self.release.release_intent_id, self.release.destination_id);
        let plans = &self.server.plans;
        let mut saved = plans.load(intent, destination).await?;
        if self.run.phase == Phase::Apply {
            let [plan] = saved.as_slice() else {
                anyhow::bail!("requires exactly one saved plan")
            };
            anyhow::ensure!(
                plan.has_changes && plan.work_dir == ".",
                "invalid proposal root"
            );
            self.report = Some(proposal_report(&saved, &self.run));
            self.run.restore(&plan.plan, plan.lock_file.as_deref())?;
        } else {
            anyhow::ensure!(saved.is_empty(), "proposal already planned");
        }
        self.child(self.run.init(), Some(Scope::Plan)).await?;
        if self.run.phase == Phase::Apply {
            self.inspect().await?;
            self.run.verify_approved_bytes(&saved[0].plan).await?;
            self.action().await?;
            self.run.close()?;
            plans
                .discard_fenced(intent, destination, Some(&self.job))
                .await?;
            return Ok(String::new());
        }

        self.action().await?;
        let (bytes, lock) = self.run.saved().await?;
        let plan = self.inspect().await?;
        self.run.verify_approved_bytes(&bytes).await?;
        saved.push(SavedPlan {
            work_dir: ".".into(),
            plan: bytes,
            lock_file: Some(lock),
            has_changes: true,
        });
        let report = proposal_report(&saved, &self.run);
        self.fence().await?.commit().await?;
        self.run.close()?;
        self.server
            .release_policies
            .record_plan(
                self.release.id,
                forest_policy::reduce(&plan)?,
                1,
                saved_plans_digest(&saved),
            )
            .await?;
        plans
            .save_fenced(intent, destination, &saved, Some(&self.job), None)
            .await?;
        Ok(report)
    }
}

struct PreviewPlanFailure {
    code: &'static str,
    error: anyhow::Error,
}

impl PreviewPlanFailure {
    fn new(code: &'static str, error: impl Into<anyhow::Error>) -> Self {
        Self {
            code,
            error: error.into(),
        }
    }
}

pub struct TerraformV1Destination {
    pub(crate) secrets: crate::secrets::SecretStore,
    pub temp: TempDirectories,
    pub artifact_files: ArtifactStagingRegistry,
    pub tf_state: TerraformStateStore,
    pub plans: TerraformPlanStore,
    pub integration_events: IntegrationEvents,
    pub release_policies: ReleasePolicies,
    pub events: EventBus,
    pub preview_address_seed: Vec<u8>,
}

async fn work_dirs(
    temp_dir: &std::path::Path,
    destination: &Destination,
    files: &[(std::path::PathBuf, String)],
) -> anyhow::Result<Vec<std::path::PathBuf>> {
    use crate::services::destination_selector;

    let destination_type = destination.destination_type.qualified();

    let items = match destination_selector::parse_items(files) {
        Ok(items) => items,
        Err(e) => {
            tracing::warn!("could not read this release's deployment items: {e:#}");
            Vec::new()
        }
    };

    if !items.is_empty() {
        let mut dirs: Vec<std::path::PathBuf> = items
            .iter()
            .filter(|parsed| parsed.item.env == destination.environment)
            .filter(|parsed| {
                forest_domain::direct_route::selects(
                    &parsed.item,
                    &destination.name,
                    &destination_type,
                )
            })
            .map(|parsed| temp_dir.join(&parsed.root))
            .collect();

        dirs.sort();
        dirs.dedup();

        return Ok(dirs);
    }

    legacy_work_dirs(temp_dir, destination).await
}

fn refuse_preview_execution(destination: &Destination) -> anyhow::Result<()> {
    anyhow::ensure!(
        !destination.metadata.contains_key(reader::KEY),
        "native preview destinations allow only a leased plan"
    );
    Ok(())
}

fn ensure_one_root(dirs: &[std::path::PathBuf], destination: &Destination) -> anyhow::Result<()> {
    match dirs {
        [] => anyhow::bail!("failed to find a destination match for submitted release"),
        [_] => Ok(()),
        many => anyhow::bail!(
            "{} terraform roots selected destination '{}' ({}); they would share one state and \
             destroy each other's resources (understory-io/forest#285). Make one component usage \
             select this destination.",
            many.len(),
            destination.name,
            many.iter()
                .map(|d| d.display().to_string())
                .collect::<Vec<_>>()
                .join(", "),
        ),
    }
}

async fn legacy_work_dirs(
    temp_dir: &std::path::Path,
    destination: &Destination,
) -> anyhow::Result<Vec<std::path::PathBuf>> {
    let env_dir = temp_dir.join(&destination.environment);

    let mut entries = tokio::fs::read_dir(&env_dir)
        .await
        .context("read dir found no destinations for env")?;

    let mut dirs = Vec::new();
    while let Some(entry) = entries.next_entry().await? {
        if !entry.file_type().await?.is_dir() {
            continue;
        }

        let entry_name = entry.file_name().to_string_lossy().to_string();
        if let Ok(re) = regex::Regex::new(&entry_name) {
            if !re.is_match(&destination.name) {
                tracing::debug!(
                    "destination (regex) is not a match: files: {}, destination_name: {}",
                    entry_name,
                    destination.name
                );
                continue;
            }
        } else if entry_name != destination.name {
            tracing::debug!(
                "destination is not a match: files: {}, destination_name: {}",
                entry_name,
                destination.name
            );
            continue;
        }

        dirs.push(
            env_dir
                .join(&entry_name)
                .join(&destination.destination_type.organisation)
                .join(format!(
                    "{}@{}",
                    destination.destination_type.name, destination.destination_type.version
                )),
        );
    }

    dirs.sort();
    Ok(dirs)
}

struct Staged {
    _temp: crate::temp_dir::GuardedTempDirectory,
    root: std::path::PathBuf,
    dirs: Vec<std::path::PathBuf>,
    modules: Option<String>,
}

impl Staged {
    async fn with_module_mirror(
        mut self,
        release: &ReleaseItem,
        destination: &Destination,
    ) -> anyhow::Result<Self> {
        let mirrored = match destination
            .metadata
            .get(NORMAL_MODULE_MIRROR_KEY)
            .map(String::as_str)
        {
            None if !proposed::enabled(destination) => return Ok(self),
            None => false,
            Some("required") => true,
            Some(_) => anyhow::bail!("{NORMAL_MODULE_MIRROR_KEY} must be required or unset"),
        };
        let environment = destination.environment.clone();
        let (destination_id, project_id) = (release.destination_id, release.project_id);
        // Keep the staging guard alive even if cancellation drops the async caller.
        tokio::task::spawn_blocking(move || {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&self.root, std::fs::Permissions::from_mode(0o700))?;
            }
            if !mirrored {
                forest_infrastructure::ports::terraform::require_local_modules(&self.dirs[0])?;
                return Ok(self);
            }
            self.modules = Some(stage_normal_modules(
                std::path::Path::new(NORMAL_MODULE_CATALOG),
                &self.dirs[0],
                destination_id,
                project_id,
                &environment,
            )?);
            Ok::<_, anyhow::Error>(self)
        })
        .await?
        .context("stage approved Terraform modules")
    }
}

fn staged_bytes<'a>(
    path: &std::path::Path,
    content: &'a str,
    decode_zip: bool,
    require_zip_encoding: bool,
    source_codec: bool,
) -> anyhow::Result<std::borrow::Cow<'a, [u8]>> {
    if source_codec && forest_manifest::native_asset::is_encoded_binary(content) {
        let name = path
            .to_str()
            .and_then(forest_manifest::native_asset::deployment_source)
            .context("invalid binary source path")?;
        forest_manifest::native_asset::source_bytes(name, content).map_err(anyhow::Error::msg)
    } else if decode_zip
        && path.extension().is_some_and(|ext| ext == "zip")
        && (require_zip_encoding || forest_manifest::native_asset::is_encoded_zip(content))
    {
        let name = path
            .to_str()
            .and_then(forest_manifest::native_asset::deployment_zip)
            .context("invalid native ZIP path")?;
        forest_manifest::native_asset::bytes(name, content).map_err(anyhow::Error::msg)
    } else {
        Ok(std::borrow::Cow::Borrowed(content.as_bytes()))
    }
}

fn root_key(root: &std::path::Path, dir: &std::path::Path) -> String {
    dir.strip_prefix(root)
        .unwrap_or(dir)
        .to_string_lossy()
        .into_owned()
}

pub fn report_stale_lock_check(
    logger: &DestinationLogger,
    state_id: &str,
    check: anyhow::Result<StaleLockCheck>,
) {
    match check {
        Ok(StaleLockCheck::Unlocked) | Ok(StaleLockCheck::HeldByThisRelease) => {}
        Ok(StaleLockCheck::Kept { lock, reason }) => {
            tracing::info!(
                state_id,
                lock_id = %lock.lock_id,
                holder = %lock.holder(),
                "terraform state is locked, leaving the lock: {reason}"
            );
            logger.log_stderr(&format!(
                "forest: terraform state {state_id} is locked ({}); leaving it: {reason}",
                lock.describe()
            ));
        }
        Ok(StaleLockCheck::Released { lock, reason }) => {
            logger.log_stderr(&format!(
                "forest: released stale terraform state lock on {state_id} ({}): {reason}",
                lock.describe()
            ));
        }
        Err(e) => {
            tracing::warn!(state_id, "could not check the terraform state lock: {e:#}");
        }
    }
}

#[derive(Default)]
struct RunEnv {
    backend: Vec<(&'static str, String)>,
    engine: Option<OpenTofu>,
    scratch: Option<std::path::PathBuf>,
    modules: Option<String>,
}

const PLAN_FILE: &str = "forest.tfplan";
const LOCK_FILE: &str = ".terraform.lock.hcl";

impl TerraformV1Destination {
    async fn validation_env(
        &self,
        release: &ReleaseItem,
        destination: &Destination,
    ) -> anyhow::Result<RunEnv> {
        let engine = OpenTofu::select(
            std::path::Path::new(CATALOG),
            destination.metadata.get(PROFILE_KEY).map(String::as_str),
            release.project_id,
            &destination.environment,
        )
        .await?;
        Ok(RunEnv {
            engine,
            ..Default::default()
        })
    }

    async fn validate_roots(
        &self,
        logger: &DestinationLogger,
        release: &ReleaseItem,
        destination: &Destination,
    ) -> anyhow::Result<ValidationReport> {
        let env = self.validation_env(release, destination).await?;
        let staged = self.stage_for_validation(release, destination).await?;
        let mut total = ValidationReport {
            valid: true,
            ..Default::default()
        };
        for dir in &staged.dirs {
            let report = validate_root(destination, dir, &env)
                .await
                .with_context(|| {
                    format!(
                        "terraform validation failed for {}",
                        root_key(&staged.root, dir)
                    )
                })?;
            total.valid &= report.valid;
            total.error_count += report.error_count;
            total.warning_count += report.warning_count;
        }
        logger.log_stdout(&format!(
            "forest: terraform validation completed: valid={}, {} errors, {} warnings",
            total.valid, total.error_count, total.warning_count
        ));
        Ok(total)
    }

    async fn backend_env(
        &self,
        release: &ReleaseItem,
        destination: &Destination,
    ) -> anyhow::Result<RunEnv> {
        let state_id = self
            .tf_state
            .resolve_state_id(destination, &release.project_id.to_string())
            .await?;
        self.env_for(&state_id, destination, release).await
    }

    async fn backend_env_clearing_stale_lock(
        &self,
        logger: &DestinationLogger,
        release: &ReleaseItem,
        destination: &Destination,
    ) -> anyhow::Result<RunEnv> {
        let state_id = self
            .tf_state
            .resolve_state_id(destination, &release.project_id.to_string())
            .await?;
        report_stale_lock_check(
            logger,
            &state_id,
            self.tf_state.check_stale_lock(&state_id, release).await,
        );
        self.env_for(&state_id, destination, release).await
    }

    async fn env_for(
        &self,
        state_id: &str,
        destination: &Destination,
        release: &ReleaseItem,
    ) -> anyhow::Result<RunEnv> {
        let engine = OpenTofu::select(
            std::path::Path::new(CATALOG),
            destination.metadata.get(PROFILE_KEY).map(String::as_str),
            release.project_id,
            &destination.environment,
        )
        .await?;
        let password = match release_jobs::current() {
            Some(current) => self.tf_state.job_credential(state_id, &current.job),
            None => self
                .tf_state
                .in_process_credential(state_id, destination, release.id),
        };
        let (base, lock, unlock) = self.tf_state.addresses(state_id);
        Ok(RunEnv {
            engine,
            backend: vec![
                ("TF_HTTP_LOCK_ADDRESS", lock),
                ("TF_HTTP_UNLOCK_ADDRESS", unlock),
                ("TF_HTTP_ADDRESS", base),
                ("TF_HTTP_PASSWORD", password),
            ],
            ..Default::default()
        })
    }

    async fn stage(
        &self,
        release: &ReleaseItem,
        destination: &Destination,
    ) -> anyhow::Result<Staged> {
        self.stage_with_native_zip(release, destination, false)
            .await
    }

    async fn stage_for_validation(
        &self,
        release: &ReleaseItem,
        destination: &Destination,
    ) -> anyhow::Result<Staged> {
        self.stage_with_native_zip(release, destination, true).await
    }

    async fn stage_with_native_zip(
        &self,
        release: &ReleaseItem,
        destination: &Destination,
        decode_zip: bool,
    ) -> anyhow::Result<Staged> {
        let temp = self.temp.create_emphemeral_temp().await?;
        let root: std::path::PathBuf = (*temp).clone();
        let (files, native) = self
            .artifact_files
            .execution_deployment(release.id, release.artifact, &destination.environment)
            .await
            .context("get files for release")?;

        if proposed::enabled(destination) && !decode_zip {
            anyhow::ensure!(native, "missing verified GitHub deployment files");
            anyhow::ensure!(
                files.iter().all(|(path, _)| path
                    .components()
                    .all(|part| matches!(part, std::path::Component::Normal(_)))),
                "invalid GitHub deployment file path"
            );
        }

        use forest_manifest::native_asset::{SOURCE_CODEC_KEY, SOURCE_CODEC_V1, is_encoded_binary};
        let source_codec = if files.iter().any(|(_, content)| is_encoded_binary(content)) {
            sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS(SELECT FROM release_states r JOIN release_intents i ON i.id=r.release_intent_id \
                  JOIN annotations a ON a.id=i.annotation_id WHERE r.release_id=$1 AND a.metadata->>($2::text)=$3)",
            )
            .bind(release.id)
            .bind(SOURCE_CODEC_KEY)
            .bind(SOURCE_CODEC_V1)
            .fetch_one(&self.tf_state.db)
            .await?
        } else {
            false
        };
        for (path, content) in &files {
            let bytes = staged_bytes(path, content, native || decode_zip, native, source_codec)?;
            let path = root.join(path);
            tracing::debug!("placing files in: {}", path.display());

            if let Some(parent) = path.parent() {
                tokio::fs::create_dir_all(parent)
                    .await
                    .context("terraform create dir")?;
            }

            let mut file = tokio::fs::File::create_new(path)
                .await
                .context("terraform create file")?;
            file.write_all(&bytes)
                .await
                .context("terraform write content")?;
            file.flush().await.context("terraform flush file")?
        }

        let dirs = work_dirs(&root, destination, &files).await?;
        ensure_one_root(&dirs, destination)?;

        Staged {
            _temp: temp,
            root,
            dirs,
            modules: None,
        }
        .with_module_mirror(release, destination)
        .await
    }

    async fn refuse_without_approved_plan(&self, release: &ReleaseItem) -> anyhow::Result<()> {
        if self
            .plans
            .plan_stage_ran(release.release_intent_id, release.destination_id)
            .await?
        {
            anyhow::bail!(
                "this release's plan stage ran against this destination, but there is no saved \
                 plan to apply (already applied, pruned, discarded after an apply that was \
                 interrupted once it had started, or made before forest#284). Refusing to re-plan \
                 and apply something nobody approved — re-run the release"
            );
        }
        Ok(())
    }

    /// Only a job interrupted before `ApplyStarted` may apply the plan again;
    /// once apply started, the interruption's transaction discards it.
    async fn keeps_plan_for_retry(&self, result: &anyhow::Result<()>) -> bool {
        if result
            .as_ref()
            .err()
            .and_then(crate::release_drain::interruption)
            .is_none()
        {
            return false;
        }
        match release_jobs::current() {
            Some(current) => matches!(current.jobs.apply_started(&current.job).await, Ok(false)),
            None => false,
        }
    }

    async fn proposal(
        &self,
        release: &ReleaseItem,
        destination: &Destination,
        phase: Phase,
    ) -> anyhow::Result<String> {
        let job = release_jobs::current()
            .context("missing local proposal job")?
            .job;
        let route = self
            .artifact_files
            .intake_route(release.id, release.artifact, &destination.environment)
            .await?;
        anyhow::ensure!(
            route.proposal().is_some()
                && route.project_id == release.project_id
                && route.destination_id == release.destination_id
                && route.destination == destination.name
                && route.organisation == destination.organisation
                && !self.plans.is_destroy_plan(release.id).await?
                && !self
                    .plans
                    .intent_destroys(release.release_intent_id, release.destination_id)
                    .await?,
            "no matching proposal for this operation"
        );
        let profile = destination
            .metadata
            .get(PROFILE_KEY)
            .context("missing engine binding")?;
        let files = self.native_files(release, destination, route).await?;
        let run = ProposalRun::prepare(route, profile, phase, files).await?;
        let state_id =
            TerraformStateStore::legacy_state_id(&route.environment, &route.project_id.to_string());
        ProposalJob {
            server: self,
            route,
            release,
            job,
            state_id,
            run,
            report: None,
        }
        .execute()
        .await
    }

    async fn preview(
        &self,
        release: &ReleaseItem,
        destination: &Destination,
    ) -> anyhow::Result<Intake> {
        let job = release_jobs::current()
            .context("preview requires a leased plan job")?
            .job;
        anyhow::ensure!(
            crate::domains::release_job::parse_job_id(&job.job_id)
                .is_some_and(|(id, attempt)| id == release.id && attempt == 1)
                && !self.plans.is_destroy_plan(release.id).await?,
            "preview requires this release's normal plan job"
        );
        let route = self
            .artifact_files
            .intake_route(release.id, release.artifact, &destination.environment)
            .await?;
        let (git_sha, policy_sha256) = route.intake().context("missing intake purpose")?;
        let mut tx = self.tf_state.db.begin().await?;
        job.check_leased(&mut tx).await?;
        let admitted_until =
            crate::services::release_registry::check_live_intake(&mut tx, release.id).await?;
        tx.commit().await?;
        let catalog_until = route.intake_clearance(chrono::Utc::now())?;
        let files = self.native_files(release, destination, route).await?;
        let (mut preview, cleared_until) = reader::Preview::prepare(
            reader::Request {
                organisation: &destination.organisation,
                project_id: release.project_id,
                destination_id: release.destination_id,
                destination: &destination.name,
                environment: &destination.environment,
                artifact: release.artifact,
                git_sha,
                policy_sha256,
                metadata: &destination.metadata,
            },
            files,
            admitted_until.min(catalog_until),
        )
        .await?;
        let state_id = TerraformStateStore::legacy_state_id(
            &destination.environment,
            &release.project_id.to_string(),
        );
        let owner = Verified {
            principal: job.principal(),
            scope: Scope::Plan,
            // Internal operation, never signed or converted into a bearer.
            expires_at: 0,
            head: None,
        };
        let lock = LockInfo {
            id: uuid::Uuid::new_v4().to_string(),
            operation: INTAKE_OPERATION.into(),
            ..Default::default()
        };
        let mut tx = self.tf_state.db.begin().await?;
        anyhow::ensure!(
            matches!(
                TerraformStateStore::lock_in(&mut tx, &state_id, &lock, &owner).await?,
                LockState::Held
            ),
            "preview could not acquire the state lock"
        );
        let mut intake = Intake {
            version: preview.state_version(),
            state_id,
            lock_id: lock.id,
            organisation: destination.organisation.clone(),
            destination: destination.name.clone(),
            release: release.id,
            git_sha: git_sha.to_owned(),
            policy_sha256: policy_sha256.to_owned(),
            cleared_until,
            grants: std::mem::take(&mut preview.grants),
            report: String::new(),
        };
        TerraformStateStore::bind_seed(&mut tx, &intake, |id, snapshot| {
            preview.stage_snapshot(id, snapshot)
        })
        .await?;
        // Recheck the live route (including its owner), grants, lease and head
        // before making either the new binding or the lock visible.
        intake.check(&mut tx, &job).await?;
        tx.commit().await?;
        // From here retain the durable lock on any uncertain exit.
        self.locked_preview(preview, &job, &mut intake).await?;
        Ok(intake)
    }

    async fn native_files(
        &self,
        release: &ReleaseItem,
        destination: &Destination,
        route: &Route,
    ) -> anyhow::Result<Vec<(std::path::PathBuf, String)>> {
        let mut files: Vec<_> = self
            .artifact_files
            .verified_deployment(release.artifact, route)
            .await?
            .into_iter()
            .map(|file| (std::path::PathBuf::from(file.file_name), file.content))
            .collect();
        let items = crate::services::destination_selector::parse_items(&files)?;
        let [item] = items.as_slice() else {
            anyhow::bail!("preview requires one native root")
        };
        anyhow::ensure!(
            item.item.env == destination.environment
                && item.item.destination == format!("^{}$", destination.name)
                && item.item.destination_type == "forest/terraform@1",
            "preview destination mismatch"
        );
        for (path, _) in &mut files {
            *path = path
                .strip_prefix(&item.root)
                .context("file outside native root")?
                .to_owned();
        }
        Ok(files)
    }

    async fn locked_preview(
        &self,
        preview: reader::Preview,
        job: &JobScope,
        intake: &mut Intake,
    ) -> anyhow::Result<()> {
        let db = &self.tf_state.db;
        let mut pin = db.acquire().await?;
        let tx = intake.fence(db, job).await?;
        run_intake_child(&mut pin, tx, job, intake.cleared_until, preview.init()).await?;

        intake.fence(db, job).await?.commit().await?;
        let mut command = preview.plan()?;
        let purpose = format!("native-preview:{}", job.principal());
        for grant in &intake.grants {
            let secret = self
                .secrets
                .resolve_reader(&intake.organisation, &purpose, grant)
                .await?;
            grant.inject(&mut command, &secret.value)?;
        }
        run_intake_child(
            &mut pin,
            intake.fence(db, job).await?,
            job,
            intake.cleared_until,
            command,
        )
        .await?;
        let output = run_intake_child(
            &mut pin,
            intake.fence(db, job).await?,
            job,
            intake.cleared_until,
            preview.show()?,
        )
        .await?;
        intake.report = preview.compare(&output)?;
        Ok(())
    }

    async fn preview_metadata(
        &self,
        release: &ReleaseItem,
    ) -> anyhow::Result<Option<(uuid::Uuid, PullRequestPreview)>> {
        let Some((annotation_id, metadata)) =
            forest_persistence::repositories::pr_preview::release_preview_metadata(
                &self.tf_state.db,
                release.release_intent_id,
                release.artifact,
                release.project_id,
            )
            .await?
        else {
            return Ok(None);
        };
        match PullRequestPreview::from_metadata(&metadata).map_err(anyhow::Error::msg)? {
            Some(preview) => Ok(Some((annotation_id, preview))),
            None => Ok(None),
        }
    }

    async fn run_preview_plan(
        &self,
        logger: &DestinationLogger,
        release: &ReleaseItem,
        destination: &Destination,
        annotation_id: uuid::Uuid,
        preview: &PullRequestPreview,
    ) -> anyhow::Result<()> {
        preview
            .validate_route(
                &destination.organisation,
                &release.project,
                &destination.name,
                &destination.environment,
            )
            .map_err(anyhow::Error::msg)?;
        anyhow::ensure!(
            !destination
                .metadata
                .values()
                .any(|value| forest_models::SecretReference::is_reference(value)),
            "preview destination contains an unresolved secret reference"
        );
        match self.preview_plan(logger, release, destination).await {
            Ok(report) => {
                forest_persistence::repositories::pr_preview::set_preview_plan_ready(
                    &self.tf_state.db,
                    annotation_id,
                    &report.summary_json,
                    &report.diff_json,
                )
                .await?;
                for line in report.resources.lines() {
                    logger.log_stdout(line);
                }
                self.emit_preview_event(release, destination, preview, "ready")
                    .await;
                Ok(())
            }
            Err(failure) => {
                if let Err(e) =
                    forest_persistence::repositories::pr_preview::set_preview_plan_failed(
                        &self.tf_state.db,
                        annotation_id,
                        failure.code,
                    )
                    .await
                {
                    tracing::warn!(error = %e, "failed to record preview plan failure");
                }
                self.emit_preview_event(release, destination, preview, failure.code)
                    .await;
                Err(failure.error)
            }
        }
    }

    async fn emit_preview_event(
        &self,
        release: &ReleaseItem,
        destination: &Destination,
        preview: &PullRequestPreview,
        state: &str,
    ) {
        self.events
            .emit(EventPayload {
                organisation: destination.organisation.clone(),
                project: release.project.clone(),
                resource_type: "github_pr_observation",
                action: "preview_plan_updated",
                resource_id: preview.number.clone(),
                metadata: preview.event_metadata(
                    &release.project,
                    &destination.environment,
                    &destination.name,
                    state,
                ),
            })
            .await;
    }

    async fn preview_plan(
        &self,
        logger: &DestinationLogger,
        release: &ReleaseItem,
        destination: &Destination,
    ) -> Result<PreviewReport, PreviewPlanFailure> {
        use forest_persistence::native_route::hubspot_state;

        let current = hubspot_state::read_current_pilot_snapshot(
            &self.tf_state.db,
            release.project_id,
            release.destination_id,
        )
        .await
        .map_err(|e| PreviewPlanFailure::new("unavailable", anyhow::Error::new(e)))?
        .ok_or_else(|| {
            PreviewPlanFailure::new("unavailable", anyhow::anyhow!("no approved HubSpot state"))
        })?;
        self.secrets
            .check_hubspot_preview_reader()
            .await
            .map_err(|e| PreviewPlanFailure::new("unavailable", anyhow::Error::new(e)))?;
        let temp = self
            .temp
            .create_emphemeral_temp()
            .await
            .map_err(|e| PreviewPlanFailure::new("unavailable", e))?;
        let base = (*temp).clone();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            tokio::fs::set_permissions(&base, std::fs::Permissions::from_mode(0o700))
                .await
                .map_err(|e| PreviewPlanFailure::new("unavailable", e))?;
        }
        let result = self
            .preview_plan_in_temp(
                logger,
                release,
                destination,
                &base,
                current.snapshot.as_bytes(),
                &current.pin,
            )
            .await;
        let cleanup = tokio::fs::remove_dir_all(&base).await;
        drop(temp);
        if let Err(e) = cleanup
            && e.kind() != std::io::ErrorKind::NotFound
        {
            return Err(PreviewPlanFailure::new("unavailable", e));
        }
        result
    }

    async fn preview_plan_in_temp(
        &self,
        logger: &DestinationLogger,
        release: &ReleaseItem,
        destination: &Destination,
        base: &std::path::Path,
        state: &[u8],
        pin: &forest_persistence::native_route::hubspot_state::Pin,
    ) -> Result<PreviewReport, PreviewPlanFailure> {
        use forest_infrastructure::ports::terraform::reader::hubspot;
        use forest_persistence::native_route::hubspot_state;

        let (files, _) = self
            .artifact_files
            .execution_deployment(release.id, release.artifact, &destination.environment)
            .await
            .map_err(|e| PreviewPlanFailure::new("unavailable", e))?;
        let items = crate::services::destination_selector::parse_items(&files)
            .map_err(|e| PreviewPlanFailure::new("unavailable", e))?;
        let [parsed] = items.as_slice() else {
            return Err(PreviewPlanFailure::new(
                "unavailable",
                anyhow::anyhow!("preview requires one native root"),
            ));
        };
        let destination_type = destination.destination_type.qualified();
        if parsed.item.env != destination.environment
            || !forest_domain::direct_route::selects(
                &parsed.item,
                &destination.name,
                &destination_type,
            )
        {
            return Err(PreviewPlanFailure::new(
                "unavailable",
                anyhow::anyhow!("preview destination mismatch"),
            ));
        }
        let mut root_files: BTreeMap<&'static str, String> = BTreeMap::new();
        let mut config_seen = false;
        for (path, content) in &files {
            let relative = path.strip_prefix(&parsed.root).map_err(|_| {
                PreviewPlanFailure::new("unavailable", anyhow::anyhow!("file outside preview root"))
            })?;
            let name = relative.to_str().ok_or_else(|| {
                PreviewPlanFailure::new("unavailable", anyhow::anyhow!("non-UTF-8 preview path"))
            })?;
            if name == "forest/config.json" {
                config_seen = true;
                continue;
            }
            let Some(known) = hubspot::ROOT_FILES.iter().find(|known| **known == name) else {
                return Err(PreviewPlanFailure::new(
                    "unavailable",
                    anyhow::anyhow!("unexpected preview deployment file"),
                ));
            };
            if content.len() > hubspot::MAX_FILE_BYTES
                || root_files.insert(*known, content.clone()).is_some()
            {
                return Err(PreviewPlanFailure::new(
                    "unavailable",
                    anyhow::anyhow!("invalid preview deployment file"),
                ));
            }
        }
        if !config_seen || root_files.len() != hubspot::ROOT_FILES.len() {
            return Err(PreviewPlanFailure::new(
                "unavailable",
                anyhow::anyhow!("incomplete preview deployment root"),
            ));
        }
        let work = base.join("work");
        hubspot::stage_plan_root(&work, &root_files)
            .map_err(|e| PreviewPlanFailure::new("unavailable", anyhow::Error::new(e)))?;
        let state_path = base.join("terraform.tfstate");
        let mut options = tokio::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            options.mode(0o600);
        }
        let mut file = options
            .open(&state_path)
            .await
            .map_err(|e| PreviewPlanFailure::new("unavailable", e))?;
        file.write_all(state)
            .await
            .map_err(|e| PreviewPlanFailure::new("unavailable", e))?;
        file.flush()
            .await
            .map_err(|e| PreviewPlanFailure::new("unavailable", e))?;
        drop(file);

        for name in ["home", "tmp", "cache", "config", "data"] {
            let dir = base.join(name);
            tokio::fs::create_dir(&dir)
                .await
                .map_err(|e| PreviewPlanFailure::new("unavailable", e))?;
        }
        let mut env = self
            .validation_env(release, destination)
            .await
            .map_err(|e| PreviewPlanFailure::new("unavailable", e))?;
        env.scratch = Some(base.to_path_buf());
        init(logger, destination, &work, &env)
            .await
            .map_err(|e| PreviewPlanFailure::new("execution_failed", e))?;
        let args = [
            "plan",
            "-input=false",
            "-detailed-exitcode",
            "-lock=false",
            "-out",
            PLAN_FILE,
        ];
        let (code, display) = run_command_status(logger, destination, &work, &env, &args)
            .await
            .map_err(|e| PreviewPlanFailure::new("execution_failed", e))?;
        match code {
            0 | 2 => {}
            other => {
                return Err(PreviewPlanFailure::new(
                    "execution_failed",
                    anyhow::anyhow!("terraform plan failed: {other}"),
                ));
            }
        }
        let plan_json = show_plan(destination, &work, &env)
            .await
            .map_err(|e| PreviewPlanFailure::new("execution_failed", e))?;
        let current = hubspot_state::is_pilot_current(&self.tf_state.db, pin)
            .await
            .map_err(|e| PreviewPlanFailure::new("unavailable", anyhow::Error::new(e)))?;
        if !current {
            return Err(PreviewPlanFailure::new(
                "stale",
                anyhow::anyhow!("HubSpot state changed during the preview plan"),
            ));
        }
        self.secrets
            .check_hubspot_preview_reader()
            .await
            .map_err(|e| PreviewPlanFailure::new("unavailable", anyhow::Error::new(e)))?;
        self.preview_report(destination, &plan_json, &display)
    }

    fn preview_report(
        &self,
        destination: &Destination,
        plan_json: &serde_json::Value,
        display: &str,
    ) -> Result<PreviewReport, PreviewPlanFailure> {
        let mut hash = <sha2::Sha256 as sha2::Digest>::new();
        sha2::Digest::update(&mut hash, b"forest/pr-preview-address/v1\0");
        sha2::Digest::update(&mut hash, destination.organisation.as_bytes());
        sha2::Digest::update(&mut hash, &self.preview_address_seed);
        let address_key: [u8; 32] = sha2::Digest::finalize(hash).into();
        PreviewReport::from_plan(plan_json, &address_key, display).map_err(|code| {
            PreviewPlanFailure::new(code, anyhow::anyhow!("preview plan summary unavailable"))
        })
    }

    async fn plan_and_save(
        &self,
        logger: &DestinationLogger,
        release: &ReleaseItem,
        destination: &Destination,
    ) -> anyhow::Result<String> {
        let destroy = self.plans.is_destroy_plan(release.id).await?;
        let mut env = self
            .backend_env_clearing_stale_lock(logger, release, destination)
            .await?;
        let staged = self.stage(release, destination).await?;
        env.modules = staged.modules;
        let (outputs, saved) = plan_roots(
            logger,
            destination,
            &env,
            &staged.root,
            &staged.dirs,
            destroy,
        )
        .await?;

        // Only the private pilot permits resource attributes on a PR. Read
        // the saved plan even on exit 0; never infer counts from log text.
        use forest_domain::pr_preview as pilot;
        let pilot = !proposed::enabled(destination)
            && destination.organisation == pilot::ORGANISATION
            && release.project == pilot::PROJECT
            && destination.environment == pilot::ENVIRONMENT
            && destination.name == pilot::DESTINATION;
        let excerpt = pilot || publishes_plan_excerpt(destination);
        let counted = excerpt || proposed::enabled(destination);
        let shown = if counted && let [dir] = staged.dirs.as_slice() {
            tokio::time::timeout(POLICY_SHOW_TIMEOUT, show_plan(destination, dir, &env))
                .await
                .ok()
                .and_then(Result::ok)
        } else {
            None
        };
        let display = counted.then(
            || forest_persistence::repositories::pr_preview::ReleasePlan {
                step: release.id,
                excerpt: shown.as_ref().and_then(|plan| {
                    let text = if excerpt { outputs[0].1.as_str() } else { "" };
                    let report = self.preview_report(destination, plan, text).ok()?;
                    Some((report.summary_json, report.diff_json))
                }),
            },
        );

        self.plans
            .save_fenced(
                release.release_intent_id,
                release.destination_id,
                &saved,
                release_jobs::current().map(|c| c.job).as_ref(),
                display,
            )
            .await
            .context("save plans")?;
        self.record_policy_plan(
            logger,
            release,
            destination,
            &env,
            &staged.dirs,
            &saved,
            destroy,
            shown.as_ref(),
        )
        .await;

        let output = join_plan_outputs(outputs);
        if destroy {
            return Ok(format!(
                "⚠ DESTROY PLAN — approving this removes everything shown below, and the deploy \
                 stage applies it as-is.\n\n{output}"
            ));
        }
        Ok(output)
    }

    async fn apply_saved(
        &self,
        logger: &DestinationLogger,
        release: &ReleaseItem,
        destination: &Destination,
        saved: Vec<SavedPlan>,
    ) -> anyhow::Result<()> {
        let mut env = self
            .backend_env_clearing_stale_lock(logger, release, destination)
            .await?;
        let staged = self.stage(release, destination).await?;
        env.modules = staged.modules;
        let plans = stage_saved_roots(
            logger,
            destination,
            &env,
            &staged.root,
            &staged.dirs,
            &saved,
        )
        .await?;
        self.record_evidence(logger, release, &plans).await;
        release_jobs::apply_starting().await?;
        apply_staged_roots(logger, destination, &env, &staged.root, &staged.dirs).await
    }

    /// Best effort: without a recorded plan for the saved one, a policy
    /// requires a human. Errors are logged by kind only: `terraform show`
    /// stderr can quote configuration.
    async fn record_policy_plan(
        &self,
        logger: &DestinationLogger,
        release: &ReleaseItem,
        destination: &Destination,
        env: &RunEnv,
        dirs: &[std::path::PathBuf],
        saved: &[SavedPlan],
        destroy: bool,
        shown: Option<&serde_json::Value>,
    ) {
        let saved_digest = saved_plans_digest(saved);
        let reduced = if destroy {
            Err("destroy plan")
        } else {
            match tokio::time::timeout(
                POLICY_SHOW_TIMEOUT,
                reduce_saved_roots(destination, env, dirs, saved, shown),
            )
            .await
            {
                Ok(Ok(plan)) => Ok(plan),
                Ok(Err(_))
                    if crate::release_drain::interrupt_signal()
                        .is_some_and(|interrupt| interrupt.is_cancelled()) =>
                {
                    Err("the server is draining")
                }
                Ok(Err(_)) => Err("the plan could not be read as JSON"),
                Err(_) => Err("reading the plan timed out"),
            }
        };
        let recorded = match reduced {
            Ok(plan) => {
                logger.log_stdout(&format!(
                    "forest: policy input recorded ({} changed resources, image-only: {})",
                    plan.changes.len(),
                    plan.image_only
                ));
                self.release_policies
                    .record_plan(release.id, plan, dirs.len() as u32, saved_digest)
                    .await
            }
            Err(reason) => {
                logger.log_stdout(&format!("forest: no policy input for this plan: {reason}"));
                self.release_policies
                    .record_unavailable(release.id, saved_digest, reason)
                    .await
            }
        };
        if recorded.is_err() {
            tracing::warn!(release_id = %release.id, "could not record the policy input for this plan");
        }
    }

    async fn record_evidence(
        &self,
        logger: &DestinationLogger,
        release: &ReleaseItem,
        plans: &[serde_json::Value],
    ) {
        let evidence = change_evidence::classify(plans);
        logger.log_stdout(&format!(
            "forest: this apply is classified as {} ({} changed resources)",
            evidence.kind.as_str(),
            evidence.resources.len()
        ));
        if let Err(e) = self
            .integration_events
            .record_evidence(release.id, evidence)
            .await
        {
            tracing::warn!(release_id = %release.id, "could not record change evidence: {e:#}");
        }
    }

    async fn run_unplanned(
        &self,
        logger: &DestinationLogger,
        release: &ReleaseItem,
        destination: &Destination,
        mode: Mode,
    ) -> anyhow::Result<()> {
        anyhow::ensure!(
            !crate::secret_refs::has_phase_credentials(&destination.metadata),
            "Terraform phase credentials require a saved plan from this release"
        );
        let env = self
            .backend_env_clearing_stale_lock(logger, release, destination)
            .await?;
        let staged = self.stage(release, destination).await?;

        for dir in &staged.dirs {
            init(logger, destination, dir, &env)
                .await
                .context("terraform init")?;

            match mode {
                Mode::Prepare => {
                    tracing::info!("running terraform plan");
                    run_command(logger, destination, dir, &env, &["plan", "-input=false"])
                        .await
                        .context("terraform plan")?;
                }
                Mode::Apply => {
                    tracing::info!("running terraform plan and apply");
                    run_command(
                        logger,
                        destination,
                        dir,
                        &env,
                        &["plan", "-input=false", "-out", PLAN_FILE],
                    )
                    .await
                    .context("terraform plan")?;
                    let plan = show_plan(destination, dir, &env).await?;
                    self.record_evidence(logger, release, std::slice::from_ref(&plan))
                        .await;
                    release_jobs::apply_starting().await?;
                    run_command(
                        logger,
                        destination,
                        dir,
                        &env,
                        &["apply", "-input=false", PLAN_FILE],
                    )
                    .await
                    .context("terraform apply")?;
                    refresh_state(logger, destination, dir, &env, &root_key(&staged.root, dir))
                        .await;
                }
            }
        }

        Ok(())
    }
}

async fn replan_roots(
    logger: &DestinationLogger,
    destination: &Destination,
    env: &RunEnv,
    dirs: &[std::path::PathBuf],
    destroy: bool,
) -> anyhow::Result<usize> {
    let mut plan_args = vec![
        "plan",
        "-input=false",
        "-detailed-exitcode",
        "-out",
        PLAN_FILE,
    ];
    if destroy {
        plan_args.push("-destroy");
    }

    let mut remaining = 0;
    for dir in dirs {
        init(logger, destination, dir, env)
            .await
            .context("terraform init")?;
        let (code, _) = run_command_status(logger, destination, dir, env, &plan_args)
            .await
            .context("terraform plan")?;
        match code {
            0 => {}
            2 => {
                let plan = show_plan(destination, dir, env).await?;
                remaining += pending_changes(&plan).max(1);
            }
            other => anyhow::bail!("terraform plan failed: {other}"),
        }
    }
    Ok(remaining)
}

/// Resource and output changes in a `terraform show -json` plan, leaving out
/// no-ops and reads.
fn pending_changes(plan: &serde_json::Value) -> usize {
    let acts = |change: &serde_json::Value| {
        change
            .get("actions")
            .and_then(serde_json::Value::as_array)
            .is_some_and(|actions| {
                actions
                    .iter()
                    .any(|a| !matches!(a.as_str(), Some("no-op" | "read")))
            })
    };
    let resources = plan
        .get("resource_changes")
        .and_then(serde_json::Value::as_array)
        .map_or(0, |changes| {
            changes
                .iter()
                .filter(|c| c.get("change").is_some_and(acts))
                .count()
        });
    let outputs = plan
        .get("output_changes")
        .and_then(serde_json::Value::as_object)
        .map_or(0, |changes| changes.values().filter(|c| acts(c)).count());
    resources + outputs
}

async fn plan_roots(
    logger: &DestinationLogger,
    destination: &Destination,
    env: &RunEnv,
    root: &std::path::Path,
    dirs: &[std::path::PathBuf],
    destroy: bool,
) -> anyhow::Result<(Vec<(String, String)>, Vec<SavedPlan>)> {
    let mut plan_args = vec![
        "plan",
        "-input=false",
        "-detailed-exitcode",
        "-out",
        PLAN_FILE,
    ];
    if destroy {
        plan_args.push("-destroy");
    }

    let mut outputs = Vec::new();
    let mut saved = Vec::new();
    for dir in dirs {
        init(logger, destination, dir, env)
            .await
            .context("terraform init")?;

        let (code, mut output) = run_command_status(logger, destination, dir, env, &plan_args)
            .await
            .context("terraform plan")?;
        let has_changes = match code {
            0 => false,
            2 => true,
            other => anyhow::bail!("terraform plan failed: {other}"),
        };

        if crate::secret_refs::private_inputs_active() {
            let count = pending_changes(&show_plan(destination, dir, env).await?);
            output = format!(
                "Terraform planned {count} changes. Raw output is withheld for private inputs."
            );
        }
        let plan = read_plan_with_modules(
            &dir.join(PLAN_FILE),
            env.engine.as_ref(),
            env.modules.as_deref(),
        )
        .await
        .context("read the saved plan")?;
        let lock_file = tokio::fs::read_to_string(dir.join(LOCK_FILE)).await;
        let lock_file = if env.engine.is_some() {
            Some(lock_file.context("read the pinned plan's provider lock")?)
        } else {
            lock_file.ok()
        };

        let key = root_key(root, dir);
        outputs.push((key.clone(), output));
        saved.push(SavedPlan {
            work_dir: key,
            plan,
            lock_file,
            has_changes,
        });
    }

    Ok((outputs, saved))
}

async fn apply_roots(
    logger: &DestinationLogger,
    destination: &Destination,
    env: &RunEnv,
    root: &std::path::Path,
    dirs: &[std::path::PathBuf],
    saved: &[SavedPlan],
) -> anyhow::Result<()> {
    stage_saved_roots(logger, destination, env, root, dirs, saved).await?;
    apply_staged_roots(logger, destination, env, root, dirs).await
}

/// Restores each root's approved plan and initialises it, returning the plans
/// as `terraform show -json` documents. Nothing is applied yet.
async fn stage_saved_roots(
    logger: &DestinationLogger,
    destination: &Destination,
    env: &RunEnv,
    root: &std::path::Path,
    dirs: &[std::path::PathBuf],
    saved: &[SavedPlan],
) -> anyhow::Result<Vec<serde_json::Value>> {
    let missing: Vec<String> = dirs
        .iter()
        .map(|dir| root_key(root, dir))
        .filter(|key| !saved.iter().any(|p| &p.work_dir == key))
        .collect();
    if !missing.is_empty() {
        anyhow::bail!(
            "the plan stage saved no plan for {} — refusing to apply what nobody reviewed. \
             Re-run the release so the plan stage covers every root",
            missing.join(", ")
        );
    }

    let mut plans = Vec::new();
    for dir in dirs {
        let key = root_key(root, dir);
        let plan = saved
            .iter()
            .find(|p| p.work_dir == key)
            .expect("checked above");

        let bytes =
            approved_plan_with_modules(&plan.plan, env.engine.as_ref(), env.modules.as_deref())?;
        if let Some(lock) = &plan.lock_file {
            tokio::fs::write(dir.join(LOCK_FILE), lock)
                .await
                .context("restore lock file")?;
        }
        tokio::fs::write(dir.join(PLAN_FILE), bytes)
            .await
            .context("restore saved plan")?;

        let args: &[&str] = if plan.lock_file.is_some() {
            &["init", "-input=false", "-lockfile=readonly"]
        } else {
            anyhow::ensure!(
                env.engine.is_none(),
                "the saved plan has no provider lock for the pinned engine; plan again"
            );
            &["init", "-input=false"]
        };
        run_command(logger, destination, dir, env, args)
            .await
            .context("terraform init with the approved plan's lock file")?;

        plans.push(show_plan(destination, dir, env).await?);
    }

    Ok(plans)
}

async fn apply_staged_roots(
    logger: &DestinationLogger,
    destination: &Destination,
    env: &RunEnv,
    root: &std::path::Path,
    dirs: &[std::path::PathBuf],
) -> anyhow::Result<()> {
    for dir in dirs {
        let key = root_key(root, dir);
        run_command(
            logger,
            destination,
            dir,
            env,
            &["apply", "-input=false", PLAN_FILE],
        )
        .await
        .with_context(|| {
            format!(
                "terraform apply of the approved plan for {key} — if terraform reports the \
                     plan as stale, the state changed after approval: re-run the release and \
                     review the new plan"
            )
        })?;
        // Split destinations apply only the saved plan. A refresh would plan
        // and apply new work under the deployment identity.
        if !crate::secret_refs::has_phase_credentials(&destination.metadata) {
            refresh_state(logger, destination, dir, env, &key).await;
        }
    }

    Ok(())
}

/// Records what the provider reports right after a root's apply succeeded,
/// so attributes that apply moved (an IAM role's `inline_policy` after its
/// policy changes) do not show up as drift. Never fails the release.
async fn refresh_state(
    logger: &DestinationLogger,
    destination: &Destination,
    dir: &std::path::Path,
    env: &RunEnv,
    key: &str,
) {
    if crate::release_drain::ensure_not_interrupted().is_err() {
        logger.log_stderr(&format!(
            "forest: not recording refreshed state for {key}: the step is being interrupted; \
             the next drift check may report this apply's own changes"
        ));
        return;
    }
    logger.log_stdout(&format!(
        "forest: recording refreshed state for {key} (plan -refresh-only, then apply it)"
    ));
    let started = std::time::Instant::now();
    let refreshed = record_refreshed_state(logger, destination, dir, env).await;
    let elapsed = started.elapsed();
    tracing::info!(
        root = key,
        elapsed_ms = elapsed.as_millis() as u64,
        ok = refreshed.is_ok(),
        "refresh-only apply after apply"
    );
    logger.log_stdout(&format!(
        "forest: refresh-only step for {key} took {:.1}s",
        elapsed.as_secs_f64()
    ));
    match refreshed {
        Ok(Refreshed::Recorded) => {}
        Ok(Refreshed::NothingToRecord) => {
            logger.log_stdout(&format!("forest: state for {key} already matches"));
        }
        Ok(Refreshed::WouldDrop(addresses)) => {
            tracing::warn!(
                root = key,
                ?addresses,
                "refresh would drop resources from state; not recording"
            );
            logger.log_stderr(&format!(
                "forest: warning: not recording refreshed state for {key}: {} read as missing \
                 right after the apply ({}), which an eventually consistent API can do just \
                 after a create. State keeps them; the next drift check shows whether they \
                 are really gone",
                addresses.len(),
                addresses.join(", ")
            ));
        }
        Err(e) => {
            tracing::warn!(
                root = key,
                "refresh-only apply after a successful apply failed: {e:#}"
            );
            logger.log_stderr(&format!(
                "forest: warning: could not record refreshed state for {key} ({e:#}); the apply \
                 succeeded, but the next drift check may report its own changes"
            ));
        }
    }
}

#[derive(Debug, PartialEq)]
enum Refreshed {
    Recorded,
    NothingToRecord,
    WouldDrop(Vec<String>),
}

async fn record_refreshed_state(
    logger: &DestinationLogger,
    destination: &Destination,
    dir: &std::path::Path,
    env: &RunEnv,
) -> anyhow::Result<Refreshed> {
    let (code, _) = run_command_status(
        logger,
        destination,
        dir,
        env,
        &[
            "plan",
            "-refresh-only",
            "-detailed-exitcode",
            "-input=false",
            "-out",
            PLAN_FILE,
        ],
    )
    .await
    .context("terraform plan -refresh-only")?;
    match code {
        0 => return Ok(Refreshed::NothingToRecord),
        2 => {}
        other => anyhow::bail!("terraform plan -refresh-only failed: {other}"),
    }
    let dropped = dropped_by_refresh(&show_plan(destination, dir, env).await?);
    if !dropped.is_empty() {
        return Ok(Refreshed::WouldDrop(dropped));
    }
    run_command(
        logger,
        destination,
        dir,
        env,
        &["apply", "-input=false", PLAN_FILE],
    )
    .await
    .context("terraform apply of the refresh-only plan")?;
    Ok(Refreshed::Recorded)
}

/// Addresses a refresh-only plan would remove from state because their
/// object read as missing.
fn dropped_by_refresh(plan: &serde_json::Value) -> Vec<String> {
    plan.get("resource_drift")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .filter(|drift| {
            drift["change"]["actions"]
                .as_array()
                .is_some_and(|actions| actions.iter().any(|a| a == "delete"))
        })
        .filter_map(|drift| drift["address"].as_str().map(str::to_string))
        .collect()
}

const POLICY_SHOW_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);

/// Identifies the saved plans a reduced plan describes. Order-independent:
/// the plan stage hashes them in staging order, a reader in the store's.
pub fn saved_plans_digest(saved: &[SavedPlan]) -> String {
    use sha2::{Digest, Sha256};
    let mut sorted: Vec<&SavedPlan> = saved.iter().collect();
    sorted.sort_by(|a, b| a.work_dir.as_bytes().cmp(b.work_dir.as_bytes()));
    let mut hash = Sha256::new();
    for plan in sorted {
        hash.update(plan.work_dir.as_bytes());
        hash.update([0]);
        hash.update(&plan.plan);
        hash.update([0]);
        hash.update(plan.lock_file.as_deref().unwrap_or_default().as_bytes());
        hash.update([0]);
    }
    hex::encode(hash.finalize())
}

async fn reduce_saved_roots(
    destination: &Destination,
    env: &RunEnv,
    dirs: &[std::path::PathBuf],
    saved: &[SavedPlan],
    shown: Option<&serde_json::Value>,
) -> anyhow::Result<forest_policy::Plan> {
    let mut plans = Vec::new();
    for (dir, saved) in dirs.iter().zip(saved) {
        if !saved.has_changes {
            continue;
        }
        let raw;
        let plan = if let Some(plan) = shown {
            plan
        } else {
            raw = show_plan(destination, dir, env).await?;
            &raw
        };
        plans.push(forest_policy::reduce(plan)?);
    }
    Ok(forest_policy::Plan::merge(plans))
}

/// The saved plan in `dir` as JSON. Read without logging: plans carry secrets.
async fn show_plan(
    destination: &Destination,
    dir: &std::path::Path,
    env: &RunEnv,
) -> anyhow::Result<serde_json::Value> {
    crate::release_drain::ensure_not_interrupted()?;

    let output = command(destination, dir, env)
        .await
        .args(["show", "-json", "-no-color", PLAN_FILE])
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output()
        .await
        .context("terraform show -json")?;
    if !output.status.success() {
        if env.scratch.is_some() || crate::secret_refs::private_inputs_active() {
            anyhow::bail!(
                "terraform show -json failed: {}",
                output.status.code().unwrap_or(-1)
            );
        }
        anyhow::bail!(
            "terraform show -json failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    serde_json::from_slice(&output.stdout).context("parse terraform show -json")
}

async fn run_command_capture(
    logger: &DestinationLogger,
    destination: &Destination,
    path: &std::path::Path,
    tf_envs: &RunEnv,
    args: &[&str],
) -> anyhow::Result<String> {
    let (code, output) = run_command_status(logger, destination, path, tf_envs, args).await?;
    if code != 0 {
        anyhow::bail!("terraform failed: {code}");
    }
    Ok(output)
}

async fn run_command_status(
    logger: &DestinationLogger,
    destination: &Destination,
    path: &std::path::Path,
    tf_envs: &RunEnv,
    args: &[&str],
) -> anyhow::Result<(i32, String)> {
    run_command_captured(logger, destination, path, tf_envs, args, false).await
}

async fn run_command_captured(
    logger: &DestinationLogger,
    destination: &Destination,
    path: &std::path::Path,
    tf_envs: &RunEnv,
    args: &[&str],
    capture_stderr: bool,
) -> anyhow::Result<(i32, String)> {
    tracing::debug!(path =% path.display(), "running terraform {} (capture)", args.join(" "));

    crate::release_drain::ensure_not_interrupted()?;

    let (mut command, inputs) =
        logged_command(logger, destination, path, tf_envs, args, false).await?;
    if inputs.is_some() {
        let code = wait_without_terraform_output(&mut command).await?;
        return Ok((code, "Terraform output withheld for private inputs.".into()));
    }
    let mut proc = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;

    let captured = Arc::new(tokio::sync::Mutex::new(String::new()));
    let quiet = tf_envs.scratch.is_some();

    let stdout_task = proc.stdout.take().map(|stdout| {
        let logger = logger.clone();
        let captured = captured.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            let mut outputs = OutputValues::default();
            while let Ok(Some(line)) = lines.next_line().await {
                for line in outputs.line(&line) {
                    if !quiet {
                        tracing::debug!("terraform@1: {}", logger.mask(&line));
                        logger.log_stdout(&line);
                    }
                    let mut buf = captured.lock().await;
                    if !buf.is_empty() {
                        buf.push('\n');
                    }
                    buf.push_str(&logger.mask(&line));
                }
            }
        })
    });
    let stderr_task = proc.stderr.take().map(|stderr| {
        let logger = logger.clone();
        let captured = captured.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                if !quiet {
                    tracing::debug!("terraform@1: {}", logger.mask(&line));
                    logger.log_stderr(&line);
                }
                if capture_stderr {
                    let mut buf = captured.lock().await;
                    if !buf.is_empty() {
                        buf.push('\n');
                    }
                    buf.push_str(&logger.mask(&line));
                }
            }
        })
    });

    let exit = crate::release_drain::wait_interruptible(&mut proc)
        .await
        .context("terraform failed")?;
    if let Some(task) = stdout_task {
        let _ = task.await;
    }
    if capture_stderr && let Some(task) = stderr_task {
        let _ = task.await;
    }

    let output = captured.lock().await.clone();
    Ok((exit.code().unwrap_or(-1), output))
}

async fn drift_roots(
    logger: &DestinationLogger,
    destination: &Destination,
    env: &RunEnv,
    root: &std::path::Path,
    dirs: &[std::path::PathBuf],
) -> anyhow::Result<Vec<DriftReport>> {
    let args = [
        "plan",
        "-refresh-only",
        "-detailed-exitcode",
        "-lock=false",
        "-input=false",
    ];

    let mut reports = Vec::new();
    for dir in dirs {
        init(logger, destination, dir, env)
            .await
            .context("terraform init")?;

        let (code, output) = run_command_status(logger, destination, dir, env, &args)
            .await
            .context("terraform plan -refresh-only")?;

        let drifted = match code {
            0 => false,
            2 => true,
            other => anyhow::bail!(
                "terraform plan -refresh-only failed ({other}) for {}:\n{output}",
                root_key(root, dir)
            ),
        };
        reports.push(DriftReport {
            work_dir: root_key(root, dir),
            drifted,
            output,
        });
    }
    Ok(reports)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LockFilePolicy {
    Require,
    Warn,
}

const LOCK_FILE_POLICY_KEY: &str = "terraform_lock_file";
const PLAN_EXCERPT_KEY: &str = "forest_pr_plan_excerpt";

/// The destination owner's consent to show changed resource attributes, as
/// OpenTofu renders them with sensitive values hidden, on pull requests.
fn publishes_plan_excerpt(destination: &Destination) -> bool {
    destination
        .metadata
        .get(PLAN_EXCERPT_KEY)
        .is_some_and(|value| value.trim() == "true")
}

fn lock_file_policy(destination: &Destination) -> anyhow::Result<LockFilePolicy> {
    match destination
        .metadata
        .get(LOCK_FILE_POLICY_KEY)
        .map(|v| v.trim())
        .unwrap_or_default()
    {
        "require" => Ok(LockFilePolicy::Require),
        "" | "warn" => Ok(LockFilePolicy::Warn),
        other => anyhow::bail!(
            "destination '{}' sets {LOCK_FILE_POLICY_KEY} = \"{other}\"; use \"require\" or \"warn\"",
            destination.name
        ),
    }
}

const LOCK_FILE_HOW_TO: &str = "commit one generated with `tofu providers lock \
     -platform=linux_amd64 -platform=linux_arm64 -platform=darwin_arm64` next to the root's \
     `terraform` block (Forest docs: guides/lock-terraform-providers)";

/// The error OpenTofu gives under `-lockfile=readonly` when the lock lists
/// other providers than the root needs. Hash additions pass; wrong hashes and
/// versions outside the constraints fail plain `init` as well.
const LOCK_DIFFERS: &str = "Provider dependency changes detected";

enum ReadonlyInit {
    Done,
    LockDiffers,
    Failed(i32),
}

async fn init_readonly(
    logger: &DestinationLogger,
    destination: &Destination,
    dir: &std::path::Path,
    env: &RunEnv,
) -> anyhow::Result<ReadonlyInit> {
    let (code, output) = run_command_captured(
        logger,
        destination,
        dir,
        env,
        &["init", "-input=false", "-lockfile=readonly"],
        true,
    )
    .await?;
    Ok(match code {
        0 => ReadonlyInit::Done,
        _ if output.contains(LOCK_DIFFERS) => ReadonlyInit::LockDiffers,
        code => ReadonlyInit::Failed(code),
    })
}

/// Fails under `require` when the root has no lock file or the lock lists
/// other providers than the root needs; under `warn` both are only logged.
/// Any other init failure fails under either setting.
async fn init(
    logger: &DestinationLogger,
    destination: &Destination,
    dir: &std::path::Path,
    env: &RunEnv,
) -> anyhow::Result<()> {
    let policy = lock_file_policy(destination)?;
    let policy = if env.engine.is_some() {
        LockFilePolicy::Require
    } else {
        policy
    };
    let committed = tokio::fs::try_exists(dir.join(LOCK_FILE))
        .await
        .unwrap_or(false);

    if !committed {
        if policy == LockFilePolicy::Require {
            anyhow::bail!(
                "this terraform root has no {LOCK_FILE}, and destination '{}' requires one \
                 ({LOCK_FILE_POLICY_KEY} = \"require\"): {LOCK_FILE_HOW_TO}",
                destination.name
            );
        }
        logger.log_stderr(&format!(
            "forest: warning: this terraform root commits no {LOCK_FILE}, so init installs \
             the newest provider versions its constraints allow. Destination '{}' will \
             refuse that once it sets {LOCK_FILE_POLICY_KEY} = \"require\": {LOCK_FILE_HOW_TO}",
            destination.name
        ));
        return run_command(logger, destination, dir, env, &["init", "-input=false"]).await;
    }

    match init_readonly(logger, destination, dir, env).await? {
        ReadonlyInit::Done => Ok(()),
        ReadonlyInit::Failed(code) => anyhow::bail!("terraform init failed: {code}"),
        ReadonlyInit::LockDiffers if policy == LockFilePolicy::Require => anyhow::bail!(
            "the committed {LOCK_FILE} lists other providers than this root uses (one \
             missing, one it no longer needs, or a registry.terraform.io entry OpenTofu \
             rewrites), and destination '{}' refuses to change it ({LOCK_FILE_POLICY_KEY} = \
             \"require\"): {LOCK_FILE_HOW_TO}",
            destination.name
        ),
        ReadonlyInit::LockDiffers => {
            logger.log_stderr(&format!(
                "forest: warning: the committed {LOCK_FILE} lists other providers than this \
                 root uses (the init error above). Continuing with an init that rewrites it; \
                 once destination '{}' sets {LOCK_FILE_POLICY_KEY} = \"require\", this release \
                 fails here: {LOCK_FILE_HOW_TO}",
                destination.name
            ));
            run_command(logger, destination, dir, env, &["init", "-input=false"]).await
        }
    }
}

async fn validate_root(
    destination: &Destination,
    dir: &std::path::Path,
    env: &RunEnv,
) -> anyhow::Result<ValidationReport> {
    let policy = if env.engine.is_some() {
        LockFilePolicy::Require
    } else {
        lock_file_policy(destination)?
    };
    let committed = tokio::fs::try_exists(dir.join(LOCK_FILE))
        .await
        .unwrap_or(false);
    if !committed && policy == LockFilePolicy::Require {
        anyhow::bail!(
            "this terraform root has no {LOCK_FILE}, and destination '{}' requires one \
             ({LOCK_FILE_POLICY_KEY} = \"require\"): {LOCK_FILE_HOW_TO}",
            destination.name
        );
    }
    let init_args: &[&str] = if committed {
        &[
            "init",
            "-backend=false",
            "-input=false",
            "-lockfile=readonly",
        ]
    } else {
        &["init", "-backend=false", "-input=false"]
    };
    std::fs::create_dir_all(dir.join(".forest-validation-home"))
        .context("create isolated validation home")?;
    let (code, _) = run_validation_command(dir, env, init_args, false)
        .await
        .context("terraform init")?;
    if code != 0 {
        anyhow::bail!("terraform init failed (exit {code})");
    }
    let (code, output) = run_validation_command(dir, env, &["validate", "-json"], true)
        .await
        .context("terraform validate")?;
    let report: serde_json::Value = serde_json::from_slice(&output)
        .with_context(|| format!("terraform validate returned no JSON report (exit {code})"))?;
    let valid = report
        .get("valid")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    let errors = report
        .get("error_count")
        .and_then(serde_json::Value::as_u64)
        .and_then(|count| u32::try_from(count).ok())
        .unwrap_or(0);
    let warnings = report
        .get("warning_count")
        .and_then(serde_json::Value::as_u64)
        .and_then(|count| u32::try_from(count).ok())
        .unwrap_or(0);
    Ok(ValidationReport {
        valid: code == 0 && valid,
        error_count: errors,
        warning_count: warnings,
    })
}

async fn validation_command(path: &std::path::Path, tf_envs: &RunEnv) -> tokio::process::Command {
    let mut cmd = if let Some(profile) = &tf_envs.engine {
        tokio::process::Command::new(profile.executable())
    } else {
        tokio::process::Command::new(resolve_terraform_exe())
    };
    cmd.env_clear().envs(inherited_env(std::env::vars()));
    let home = path.join(".forest-validation-home");
    cmd.current_dir(path)
        .env("HOME", &home)
        .env("XDG_CACHE_HOME", home.join(".cache"))
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_DATA_HOME", home.join(".local/share"))
        .env("NO_COLOR", "1")
        .env("TF_IN_AUTOMATION", "true")
        .env("TF_INPUT", "false")
        .env("AWS_EC2_METADATA_DISABLED", "true")
        .env("AWS_CONFIG_FILE", "/dev/null")
        .env("AWS_SHARED_CREDENTIALS_FILE", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("CHECKPOINT_DISABLE", "1")
        .env("CI", "true");
    configure_provider_installation(&mut cmd, path, false).await;
    cmd
}

struct ProcessGroupGuard {
    pgid: Option<i32>,
}

impl Drop for ProcessGroupGuard {
    fn drop(&mut self) {
        kill_process_group(self.pgid);
    }
}

fn kill_process_group(pgid: Option<i32>) {
    if let Some(pgid) = pgid {
        // The child leads its own process group; provider and module-fetch
        // descendants stay in that group and must not outlive the validation.
        unsafe {
            libc::kill(-pgid, libc::SIGKILL);
        }
    }
}

async fn run_validation_command(
    path: &std::path::Path,
    tf_envs: &RunEnv,
    args: &[&str],
    capture_stdout: bool,
) -> anyhow::Result<(i32, Vec<u8>)> {
    crate::release_drain::ensure_not_interrupted()?;
    let mut cmd = validation_command(path, tf_envs).await;
    cmd.args(args)
        .arg("-no-color")
        .stdin(Stdio::null())
        .stdout(if capture_stdout {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .process_group(0);
    let mut child = cmd.spawn().context("start terraform validation")?;
    let pgid = child.id().and_then(|pid| i32::try_from(pid).ok());
    let _group = ProcessGroupGuard { pgid };
    let work = async {
        if capture_stdout {
            let stdout = child
                .stdout
                .take()
                .context("missing validation output pipe")?;
            let (status, output) = tokio::try_join!(
                async {
                    Ok::<_, anyhow::Error>(
                        crate::release_drain::wait_interruptible(&mut child).await?,
                    )
                },
                read_bounded_output(stdout)
            )?;
            Ok::<_, anyhow::Error>((status.code().unwrap_or(-1), output))
        } else {
            let status = crate::release_drain::wait_interruptible(&mut child).await?;
            Ok((status.code().unwrap_or(-1), Vec::new()))
        }
    };
    match tokio::time::timeout(std::time::Duration::from_secs(300), work).await {
        Ok(result) => result,
        Err(_) => {
            kill_process_group(pgid);
            let _ = child.wait().await;
            anyhow::bail!("terraform validation timed out");
        }
    }
}

async fn read_bounded_output(mut reader: impl AsyncRead + Unpin) -> anyhow::Result<Vec<u8>> {
    const LIMIT: usize = 4 * 1024 * 1024;
    let mut output = Vec::new();
    let mut limited = (&mut reader).take(LIMIT as u64 + 1);
    limited.read_to_end(&mut output).await?;
    anyhow::ensure!(
        output.len() <= LIMIT,
        "terraform validation output exceeded limit"
    );
    Ok(output)
}

async fn run_command(
    logger: &DestinationLogger,
    destination: &Destination,
    path: &std::path::Path,
    tf_envs: &RunEnv,
    args: &[&str],
) -> anyhow::Result<()> {
    tracing::debug!(path =% path.display(), "running terraform {}", args.join(" "));

    crate::release_drain::ensure_not_interrupted()?;

    let (mut command, inputs) =
        logged_command(logger, destination, path, tf_envs, args, false).await?;
    if inputs.is_some() {
        let code = wait_without_terraform_output(&mut command).await?;
        anyhow::ensure!(
            code == 0,
            "terraform failed: {code} (output withheld for private inputs)"
        );
        return Ok(());
    }
    let mut proc = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;

    let quiet = tf_envs.scratch.is_some();
    if let Some(stdout) = proc.stdout.take() {
        let logger = logger.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            let mut outputs = OutputValues::default();
            while let Ok(Some(line)) = lines.next_line().await {
                if quiet {
                    continue;
                }
                for line in outputs.line(&line) {
                    tracing::debug!("terraform@1: {}", logger.mask(&line));
                    logger.log_stdout(&line);
                }
            }
        });
    }
    if let Some(stderr) = proc.stderr.take() {
        let logger = logger.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                if !quiet {
                    tracing::debug!("terraform@1: {}", logger.mask(&line));
                    logger.log_stderr(&line);
                }
            }
        });
    }

    let exit = crate::release_drain::wait_interruptible(&mut proc)
        .await
        .context("terraform failed")?;
    if !exit.success() {
        anyhow::bail!("terraform failed: {}", exit.code().unwrap_or(-1));
    }

    tracing::debug!("terraform command success");

    Ok(())
}

async fn wait_without_terraform_output(
    command: &mut tokio::process::Command,
) -> anyhow::Result<i32> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    Ok(crate::release_drain::wait_interruptible(&mut child)
        .await?
        .code()
        .unwrap_or(-1))
}

async fn logged_command(
    logger: &DestinationLogger,
    destination: &Destination,
    path: &std::path::Path,
    tf_envs: &RunEnv,
    args: &[&str],
    proposed: bool,
) -> anyhow::Result<(
    tokio::process::Command,
    Option<crate::secret_refs::PrivateInputFile>,
)> {
    let mut cmd = command(destination, path, tf_envs).await;
    let inputs =
        crate::secret_refs::stage_phase_inputs(destination, path, args.first().copied(), proposed)
            .await?;
    if args.first() == Some(&"init")
        && let Some(engine) = &tf_envs.engine
    {
        logger.log_stdout(&format!("forest: verified engine {}", engine.identity()));
    }
    if let Some(inputs) = &inputs {
        let (operation, flags) = args
            .split_first()
            .expect("private inputs require plan or apply");
        cmd.arg(operation)
            .arg("-var-file")
            .arg(inputs.path())
            .args(flags);
    } else {
        cmd.args(args);
    }
    cmd.arg("-no-color");
    Ok((cmd, inputs))
}

fn http_backend_protocol(cmd: &mut tokio::process::Command) {
    cmd.env("TF_HTTP_LOCK_METHOD", "POST")
        .env("TF_HTTP_UNLOCK_METHOD", "POST")
        .env("TF_HTTP_USERNAME", "forest-terraform-v1");
}

fn proposal_backend(
    cmd: &mut tokio::process::Command,
    state: &TerraformStateStore,
    state_id: &str,
    password: String,
) {
    let (base, lock, unlock) = state.addresses(state_id);
    http_backend_protocol(cmd);
    cmd.env("TF_HTTP_ADDRESS", base)
        .env("TF_HTTP_LOCK_ADDRESS", lock)
        .env("TF_HTTP_UNLOCK_ADDRESS", unlock)
        .env("TF_HTTP_PASSWORD", password);
}

async fn command(
    destination: &Destination,
    path: &std::path::Path,
    tf_envs: &RunEnv,
) -> tokio::process::Command {
    let mut cmd = if let Some(profile) = &tf_envs.engine {
        tokio::process::Command::new(profile.executable())
    } else {
        tokio::process::Command::new(resolve_terraform_exe())
    };
    let split = crate::secret_refs::has_phase_credentials(&destination.metadata);
    cmd.env_clear().envs(
        inherited_env(std::env::vars())
            .into_iter()
            .filter(|(key, _)| {
                !split
                    || matches!(
                        key.as_str(),
                        "PATH" | "LANG" | "LC_ALL" | "TZ" | "SSL_CERT_FILE" | "SSL_CERT_DIR"
                    )
            }),
    );
    http_backend_protocol(&mut cmd);
    if split {
        cmd.env("HOME", "/dev/null")
            .env("XDG_CONFIG_HOME", "/dev/null")
            .env("XDG_DATA_HOME", "/dev/null")
            // With HOME/XDG disabled, the default config path can emit a
            // warning on stdout even for `show -json`.
            .env("TF_CLI_CONFIG_FILE", "/dev/null")
            .env("AWS_CONFIG_FILE", "/dev/null")
            .env("AWS_SHARED_CREDENTIALS_FILE", "/dev/null")
            .env("AWS_EC2_METADATA_DISABLED", "true")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_TERMINAL_PROMPT", "0");
    }
    if let Some(scratch) = &tf_envs.scratch {
        cmd.env("HOME", scratch.join("home"))
            .env("TMPDIR", scratch.join("tmp"))
            .env("XDG_CACHE_HOME", scratch.join("cache"))
            .env("XDG_CONFIG_HOME", scratch.join("config"))
            .env("XDG_DATA_HOME", scratch.join("data"))
            .env("CHECKPOINT_DISABLE", "1");
    }
    cmd.current_dir(path)
        .env("NO_COLOR", "1")
        .env("TF_IN_AUTOMATION", "true")
        .env("TF_INPUT", "false")
        .env("TF_HTTP_RETRY_MAX", "10")
        .env("TF_HTTP_RETRY_WAIT_MAX", "30")
        .env("CI", "true");
    for (k, v) in &tf_envs.backend {
        cmd.env(k, v);
    }

    configure_provider_installation(&mut cmd, path, tf_envs.scratch.is_some()).await;

    if split {
        if let Some(region) = destination.metadata.get("aws_region") {
            cmd.env("AWS_REGION", region)
                .env("AWS_DEFAULT_REGION", region);
        }
        crate::secret_refs::set_phase_env(&mut cmd);
    } else {
        cmd.envs(destination_aws_env(destination, std::env::vars()));
        if let Some(aws_config) = write_aws_profile(path, destination).await {
            cmd.env("AWS_CONFIG_FILE", &aws_config)
                .env("AWS_PROFILE", "forest");
        }
    }

    if let Some(n) = parallelism(destination) {
        let arg = format!("-parallelism={n}");
        cmd.env("TF_CLI_ARGS_plan", &arg)
            .env("TF_CLI_ARGS_apply", &arg);
    }

    for (k, v) in &destination.metadata {
        if k != PROFILE_KEY
            && k != PLAN_EXCERPT_KEY
            && k != NORMAL_MODULE_MIRROR_KEY
            && (!split
                || (!crate::secret_refs::phase_metadata_key(k)
                    && k != "forest_github_source"
                    && !k.starts_with("forest_native_")))
        {
            cmd.env(format!("TF_VAR_{k}"), v);
        }
    }

    cmd
}

async fn configure_provider_installation(
    cmd: &mut tokio::process::Command,
    path: &std::path::Path,
    isolated: bool,
) {
    if !isolated && let Some(cache) = plugin_cache_dir().await {
        cmd.env("TF_PLUGIN_CACHE_DIR", cache);
    }

    let bundled = std::env::var_os("FOREST_TERRAFORM_BUNDLED_PROVIDERS")
        .map(std::path::PathBuf::from)
        .filter(|dir| dir.is_dir());
    let mirror_url = std::env::var("FOREST_TERRAFORM_PROVIDER_MIRROR_URL").ok();
    if let Some(config) = provider_installation(bundled.as_deref(), mirror_url.as_deref()) {
        let cli_config = path.join(".terraformrc");
        tokio::fs::write(&cli_config, config).await.ok();
        cmd.env("TF_CLI_CONFIG_FILE", &cli_config);
    }
}

/// Providers shipped in the forest-server image. Forest's own provider is one,
/// so a project can manage its organisation through a terraform destination.
const BUNDLED_PROVIDERS: &[&str] = &["registry.terraform.io/understory-io/forest"];

/// The CLI configuration for provider installation: bundled providers come
/// from the image's filesystem mirror, everything else from the network mirror
/// or the registries.
fn provider_installation(
    bundled: Option<&std::path::Path>,
    mirror_url: Option<&str>,
) -> Option<String> {
    if bundled.is_none() && mirror_url.is_none() {
        return None;
    }
    let sources = BUNDLED_PROVIDERS
        .iter()
        .map(|s| format!("\"{s}\""))
        .collect::<Vec<_>>()
        .join(", ");
    let mut config = String::from("provider_installation {\n");
    let exclude = match bundled {
        Some(dir) => {
            config.push_str(&format!(
                "  filesystem_mirror {{\n    path    = \"{}\"\n    include = [{sources}]\n  }}\n",
                dir.display()
            ));
            format!("\n    exclude = [{sources}]")
        }
        None => String::new(),
    };
    match mirror_url {
        Some(url) => config.push_str(&format!(
            "  network_mirror {{\n    url = \"{url}\"{exclude}\n  }}\n"
        )),
        None => config.push_str(&format!("  direct {{{exclude}\n  }}\n")),
    }
    config.push_str("}\n");
    Some(config)
}

/// The part of forest-server's environment Terraform and its providers may
/// see: system plumbing only, never credentials or configuration. A project's
/// Terraform is code its authors control, so the database URL, keys and the
/// server's own AWS identity stay out; a destination brings its own.
fn inherited_env(vars: impl Iterator<Item = (String, String)>) -> Vec<(String, String)> {
    const SYSTEM: &[&str] = &[
        "PATH",
        "HOME",
        "USER",
        "TMPDIR",
        "TMP",
        "TEMP",
        "LANG",
        "LC_ALL",
        "TZ",
        "SSL_CERT_FILE",
        "SSL_CERT_DIR",
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "NO_PROXY",
        "http_proxy",
        "https_proxy",
        "no_proxy",
    ];
    vars.filter(|(k, _)| SYSTEM.contains(&k.as_str())).collect()
}

const CONTAINER_CREDENTIALS: &[&str] = &[
    "AWS_CONTAINER_CREDENTIALS_RELATIVE_URI",
    "AWS_CONTAINER_CREDENTIALS_FULL_URI",
    "AWS_CONTAINER_AUTHORIZATION_TOKEN",
    "AWS_CONTAINER_AUTHORIZATION_TOKEN_FILE",
];

/// AWS settings from the destination. The task's container credentials are
/// passed only when the destination needs them: to assume its `aws_role_arn`
/// without static keys, or when it opts into running as Forest's own identity
/// with `aws_credentials = "server"`.
fn destination_aws_env(
    destination: &Destination,
    server_env: impl Iterator<Item = (String, String)>,
) -> Vec<(String, String)> {
    let get = |k: &str| {
        destination
            .metadata
            .get(k)
            .map(String::as_str)
            .unwrap_or_default()
    };
    let mut env = Vec::new();
    if !get("aws_region").is_empty() {
        env.push(("AWS_REGION".to_string(), get("aws_region").to_string()));
        env.push((
            "AWS_DEFAULT_REGION".to_string(),
            get("aws_region").to_string(),
        ));
    }
    let assumes_with_task_role = !get("aws_role_arn").is_empty()
        && (get("aws_access_key_id").is_empty() || get("aws_secret_access_key").is_empty());
    if assumes_with_task_role || get("aws_credentials") == "server" {
        env.extend(server_env.filter(|(k, _)| CONTAINER_CREDENTIALS.contains(&k.as_str())));
    }
    env
}

fn parallelism(destination: &Destination) -> Option<u32> {
    destination
        .metadata
        .get("tf_parallelism")
        .and_then(|v| v.trim().parse::<u32>().ok())
        .filter(|n| *n > 0)
}

async fn plugin_cache_dir() -> Option<std::path::PathBuf> {
    let dir = match std::env::var("FOREST_TERRAFORM_PLUGIN_CACHE_DIR") {
        Ok(dir) if dir.is_empty() => return None,
        Ok(dir) => std::path::PathBuf::from(dir),
        Err(_) => std::env::temp_dir()
            .join("forest")
            .join("terraform-plugin-cache"),
    };
    match tokio::fs::create_dir_all(&dir).await {
        Ok(()) => Some(dir),
        Err(e) => {
            tracing::warn!(dir = %dir.display(), "terraform plugin cache unavailable, downloading providers per run: {e}");
            None
        }
    }
}

fn join_plan_outputs(outputs: Vec<(String, String)>) -> String {
    if outputs.len() == 1 {
        return outputs
            .into_iter()
            .next()
            .map(|(_, o)| o)
            .unwrap_or_default();
    }
    outputs
        .into_iter()
        .map(|(dir, output)| format!("── {dir} ──\n{output}"))
        .collect::<Vec<_>>()
        .join("\n\n")
}

#[async_trait::async_trait]
impl DestinationEdge for TerraformV1Destination {
    fn name(&self) -> DestinationIndex {
        DestinationIndex {
            organisation: "forest".into(),
            name: "terraform".into(),
            version: 1,
        }
    }

    fn description(&self) -> &str {
        "Provision infrastructure with Terraform using an HTTP backend for remote state."
    }

    fn metadata_schema(&self) -> Vec<forest_models::MetadataFieldSchema> {
        vec![
            forest_models::MetadataFieldSchema {
                name: "tf_workspace".into(),
                label: "Terraform Workspace".into(),
                description:
                    "Terraform workspace name. Defaults to the environment name when unset.".into(),
                required: false,
                field_type: "text".into(),
                default_value: String::new(),
                sensitive: false,
            },
            forest_models::MetadataFieldSchema {
                name: "aws_credentials".into(),
                label: "AWS credentials".into(),
                description: "Set to \"server\" to let this destination's Terraform run as \
                              forest-server's own AWS identity. Unset, it gets AWS credentials \
                              only from aws_role_arn or its own keys."
                    .into(),
                required: false,
                field_type: "text".into(),
                default_value: String::new(),
                sensitive: false,
            },
            forest_models::MetadataFieldSchema {
                name: PROFILE_KEY.into(),
                label: "OpenTofu versions".into(),
                description: "JSON list of project_id, environment and exact version from the \
                    operator catalog. Matching roots require a provider lock. Unmatched \
                    projects and environments keep the server default."
                    .into(),
                required: false,
                field_type: "text".into(),
                default_value: String::new(),
                sensitive: false,
            },
            forest_models::MetadataFieldSchema {
                name: LOCK_FILE_POLICY_KEY.into(),
                label: "Lock file".into(),
                description: "\"require\": every Terraform root must commit a \
                              .terraform.lock.hcl that init leaves unchanged, or the release \
                              fails. \"warn\" (the default) reports a missing or mismatched \
                              lock file in the release log and lets init resolve providers."
                    .into(),
                required: false,
                field_type: "text".into(),
                default_value: "warn".into(),
                sensitive: false,
            },
            forest_models::MetadataFieldSchema {
                name: PLAN_EXCERPT_KEY.into(),
                label: "Plan excerpt on pull requests".into(),
                description: "\"true\": pull request comments show the changed resources as \
                              OpenTofu renders them, with sensitive attributes hidden. Unset, \
                              they show counts only. Values in attributes not marked \
                              sensitive become visible to everyone who can read the repository."
                    .into(),
                required: false,
                field_type: "text".into(),
                default_value: String::new(),
                sensitive: false,
            },
            forest_models::MetadataFieldSchema {
                name: "tf_parallelism".into(),
                label: "Parallelism".into(),
                description: "Number of concurrent resource operations (terraform -parallelism)."
                    .into(),
                required: false,
                field_type: "number".into(),
                default_value: "10".into(),
                sensitive: false,
            },
        ]
    }

    async fn prepare(
        &self,
        logger: &DestinationLogger,
        release: &ReleaseItem,
        destination: &Destination,
    ) -> anyhow::Result<()> {
        refuse_preview_execution(destination)?;
        crate::secret_refs::require_phase(
            &destination.metadata,
            crate::secret_refs::TerraformPhase::Apply,
        )?;
        let github = self.github_execution(release, destination).await?;
        if github {
            self.refuse_proposed_apply(release).await?;
        }
        if self
            .plans
            .has_saved(release.release_intent_id, release.destination_id)
            .await?
        {
            logger.log_stdout("forest: applying the plan approved in this release's plan stage");
            return Ok(());
        }
        anyhow::ensure!(
            !github && !crate::secret_refs::has_phase_credentials(&destination.metadata),
            "missing approved Terraform plan"
        );
        anyhow::ensure!(
            !bootstrap::protected_project(release.project_id),
            "missing approved bootstrap plan"
        );
        self.refuse_without_approved_plan(release).await?;

        self.run_unplanned(logger, release, destination, Mode::Prepare)
            .await
            .context("terraform plan failed")?;

        Ok(())
    }

    async fn release(
        &self,
        logger: &DestinationLogger,
        release: &ReleaseItem,
        destination: &Destination,
    ) -> anyhow::Result<()> {
        refuse_preview_execution(destination)?;
        crate::secret_refs::require_phase(
            &destination.metadata,
            crate::secret_refs::TerraformPhase::Apply,
        )?;
        let github = self.github_execution(release, destination).await?;
        if github {
            self.refuse_proposed_apply(release).await?;
        }
        if !github && bootstrap::protected_project(release.project_id) {
            self.proposal(release, destination, Phase::Apply).await?;
            return Ok(());
        }
        let (intent, dest) = (release.release_intent_id, release.destination_id);
        let saved = self.plans.load(intent, dest).await?;

        if saved.is_empty() {
            anyhow::ensure!(
                !github && !crate::secret_refs::has_phase_credentials(&destination.metadata),
                "missing approved Terraform plan"
            );
            self.refuse_without_approved_plan(release).await?;

            return self
                .run_unplanned(logger, release, destination, Mode::Apply)
                .await
                .context("terraform apply failed");
        }

        let result = self.apply_saved(logger, release, destination, saved).await;

        if self.keeps_plan_for_retry(&result).await {
            logger.log_stdout(
                "forest: keeping the saved plan: the apply was interrupted before it started \
                 applying, and the retry applies it",
            );
        } else if let Err(e) = self
            .plans
            .discard_fenced(
                intent,
                dest,
                release_jobs::current().map(|c| c.job).as_ref(),
            )
            .await
        {
            tracing::warn!("could not discard applied plans: {e:#}");
        }

        result.context("terraform apply failed")
    }

    async fn remaining_changes(
        &self,
        logger: &DestinationLogger,
        release: &ReleaseItem,
        destination: &Destination,
    ) -> anyhow::Result<Option<usize>> {
        let (intent, dest) = (release.release_intent_id, release.destination_id);
        refuse_preview_execution(destination)?;
        crate::secret_refs::require_phase(
            &destination.metadata,
            crate::secret_refs::TerraformPhase::Plan,
        )?;
        if self.github_execution(release, destination).await? {
            self.refuse_proposed_apply(release).await?;
        }
        anyhow::ensure!(
            !bootstrap::protected_project(release.project_id),
            "interrupted bootstrap apply requires reconciliation"
        );
        let destroy = self.plans.intent_destroys(intent, dest).await?;
        let env = self
            .backend_env_clearing_stale_lock(logger, release, destination)
            .await?;
        let staged = self.stage(release, destination).await?;
        let remaining = replan_roots(logger, destination, &env, &staged.dirs, destroy)
            .await
            .context("terraform plan after an interrupted apply failed")?;

        if let Err(e) = self
            .plans
            .discard_fenced(
                intent,
                dest,
                release_jobs::current().map(|c| c.job).as_ref(),
            )
            .await
        {
            tracing::warn!("could not discard the interrupted apply's plans: {e:#}");
        }
        Ok(Some(remaining))
    }

    async fn validate(
        &self,
        logger: &DestinationLogger,
        release: &ReleaseItem,
        destination: &Destination,
    ) -> anyhow::Result<ValidationReport> {
        refuse_preview_execution(destination)?;
        self.validate_roots(logger, release, destination).await
    }

    async fn plan(
        &self,
        logger: &DestinationLogger,
        release: &ReleaseItem,
        destination: &Destination,
    ) -> anyhow::Result<Option<String>> {
        refuse_preview_execution(destination)?;
        crate::secret_refs::require_phase(
            &destination.metadata,
            crate::secret_refs::TerraformPhase::Plan,
        )?;
        let github = self.github_execution(release, destination).await?;
        if let Some((annotation_id, preview)) = self.preview_metadata(release).await? {
            if github {
                return self
                    .run_proposed_plan(logger, release, destination, annotation_id, &preview)
                    .await
                    .map(Some);
            }
            self.run_preview_plan(logger, release, destination, annotation_id, &preview)
                .await?;
            return Ok(None);
        }
        if !github && bootstrap::protected_project(release.project_id) {
            return self
                .proposal(release, destination, Phase::Plan)
                .await
                .map(Some);
        }
        let output = self
            .plan_and_save(logger, release, destination)
            .await
            .context("terraform plan failed")?;

        Ok(Some(output))
    }

    async fn intake(
        &self,
        release: &ReleaseItem,
        destination: &Destination,
    ) -> anyhow::Result<Intake> {
        self.preview(release, destination).await
    }

    fn supports_plan(&self) -> bool {
        true
    }

    async fn drift(
        &self,
        logger: &DestinationLogger,
        deployed: &ReleaseItem,
        destination: &Destination,
    ) -> anyhow::Result<Option<Vec<DriftReport>>> {
        refuse_preview_execution(destination)?;
        crate::secret_refs::require_phase(
            &destination.metadata,
            crate::secret_refs::TerraformPhase::Plan,
        )?;
        anyhow::ensure!(
            !bootstrap::protected_project(deployed.project_id),
            "bootstrap requires an explicit plan"
        );
        let env = self.backend_env(deployed, destination).await?;
        let staged = self.stage(deployed, destination).await?;
        let reports = drift_roots(logger, destination, &env, &staged.root, &staged.dirs).await?;
        Ok(Some(reports))
    }
}

enum Mode {
    Prepare,
    Apply,
}

async fn write_aws_profile(
    path: &std::path::Path,
    destination: &Destination,
) -> Option<std::path::PathBuf> {
    let role_arn = destination
        .metadata
        .get("aws_role_arn")
        .map(String::as_str)
        .unwrap_or_default();
    if role_arn.is_empty() {
        return None;
    }

    let region = destination
        .metadata
        .get("aws_region")
        .map(String::as_str)
        .unwrap_or("eu-west-1");

    let mut session_name = format!("forest-{}", destination.environment);
    session_name.truncate(64);
    let session_name: String = session_name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || "+=,.@-_".contains(c) {
                c
            } else {
                '-'
            }
        })
        .collect();

    let access_key = destination
        .metadata
        .get("aws_access_key_id")
        .map(String::as_str)
        .unwrap_or_default();
    let secret_key = destination
        .metadata
        .get("aws_secret_access_key")
        .map(String::as_str)
        .unwrap_or_default();

    let mut lines: Vec<String> = Vec::new();

    if !access_key.is_empty() && !secret_key.is_empty() {
        lines.push("[profile forest-source]".into());
        lines.push(format!("aws_access_key_id = {access_key}"));
        lines.push(format!("aws_secret_access_key = {secret_key}"));
        lines.push(String::new());
        lines.push("[profile forest]".into());
        lines.push(format!("role_arn = {role_arn}"));
        lines.push("source_profile = forest-source".into());
    } else {
        lines.push("[profile forest]".into());
        lines.push(format!("role_arn = {role_arn}"));
        lines.push("credential_source = EcsContainer".into());
    }

    lines.push(format!("role_session_name = {session_name}"));
    lines.push(format!("region = {region}"));

    let config = format!("{}\n", lines.join("\n"));

    let config_path = path.join(".aws-config");
    if let Err(e) = tokio::fs::write(&config_path, config).await {
        tracing::error!(
            error = %e,
            path = %config_path.display(),
            "could not write the AWS profile for the assumed role"
        );
        return None;
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ =
            tokio::fs::set_permissions(&config_path, std::fs::Permissions::from_mode(0o600)).await;
    }

    tracing::debug!(
        role_arn = %role_arn,
        chained = !access_key.is_empty(),
        "terraform will assume a role"
    );

    Some(config_path)
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn intake_fixture(db: &PgPool) -> anyhow::Result<(Intake, JobScope)> {
        let release = uuid::Uuid::now_v7();
        let job = JobScope {
            job_id: crate::domains::release_job::job_id(release, 1),
            fence: 3,
        };
        let proof = Intake {
            state_id: "dev.fixture".into(),
            lock_id: "owned".into(),
            version: 1,
            organisation: "example".into(),
            destination: "example-dev".into(),
            release,
            git_sha: "a".repeat(40),
            policy_sha256: "d".repeat(64),
            cleared_until: chrono::Utc::now() + chrono::Duration::minutes(10),
            grants: Vec::new(),
            report: "matched".into(),
        };
        let mut conn = db.acquire().await?;
        sqlx::query("WITH a AS (
            INSERT INTO annotations(slug,artifact_id,metadata,source,context,project_id,ref)
            VALUES('fixture',$1,'{}','{}','{}',gen_random_uuid(),jsonb_build_object('commit_sha',$2::text)) RETURNING *
        ), i AS (
            INSERT INTO release_intents(artifact,annotation_id,project_id,stages)
            SELECT artifact_id,id,project_id,jsonb_build_object('plan',jsonb_build_object('native_intake',$3::text)) FROM a RETURNING *
        ), r AS (
            INSERT INTO release_states(release_id,release_intent_id,project_id,destination_id,artifact_id,status,mode,stage_id)
            SELECT $1,id,project_id,gen_random_uuid(),artifact,'RUNNING','plan','plan' FROM i RETURNING *
        )
        INSERT INTO release_jobs(id,organisation,release_state_id,attempt,destination_id,kind,state,fence,leased_until,stream_version)
        SELECT $4,'example',release_id,1,destination_id,'plan','claimed',3,now()+interval '1 minute',3 FROM r")
            .bind(release).bind(&proof.git_sha).bind(&proof.policy_sha256).bind(&job.job_id)
            .execute(&mut *conn).await?;
        sqlx::query("INSERT INTO terraform_state_bindings(state_id,organisation,destination) VALUES($1,$2,$3)")
            .bind(&proof.state_id).bind(&proof.organisation).bind(&proof.destination).execute(&mut *conn).await?;
        sqlx::query("INSERT INTO terraform_states(state_id,content) VALUES ($1,'{}')")
            .bind(&proof.state_id)
            .execute(&mut *conn)
            .await?;
        sqlx::query(
            "INSERT INTO terraform_state_locks(state_id,lock_id,operation,principal,release_id)
                     VALUES($1,'owned','native-preview',$2,$3)",
        )
        .bind(&proof.state_id)
        .bind(job.principal())
        .bind(release)
        .execute(&mut *conn)
        .await?;
        Ok((proof, job))
    }

    async fn proposal_state(db: &PgPool) -> anyhow::Result<(JobScope, i64, String)> {
        use sha2::Digest as _;
        let (_, job) = intake_fixture(db).await?;
        let seed = r#"{"version":4,"terraform_version":"1.13.11","serial":42,"lineage":"4a379b09-3b16-4291-b89f-8779b3c079d2","outputs":{},"resources":[]}"#;
        let version = sqlx::query_scalar(
            "INSERT INTO terraform_states(state_id,content) VALUES ('aws.fixture',$1) RETURNING id",
        )
        .bind(seed)
        .fetch_one(db)
        .await?;
        Ok((job, version, format!("{:x}", sha2::Sha256::digest(seed))))
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn a_proposal_backend_lock_checks_the_exact_state_after_the_child_starts(
        db: PgPool,
    ) -> anyhow::Result<()> {
        let (job, version, hash) = proposal_state(&db).await?;
        let store = TerraformStateStore {
            db: db.clone(),
            key: CredentialKey::derive(b"isolated test"),
            stale_lock_after: std::time::Duration::ZERO,
            replica_gone_after: std::time::Duration::ZERO,
            external_url: String::new(),
        };
        let id = "aws.fixture";
        let lock = LockInfo {
            id: "proposal".into(),
            ..Default::default()
        };
        for scope in [Scope::Plan, Scope::ReadWrite] {
            let check = |version, sha| {
                store.key.verify(
                    id,
                    &store
                        .key
                        .issue_pinned(id, scope, &job.principal(), version, sha),
                )
            };
            let exact = check(version, &hash).unwrap();
            assert!(matches!(
                store.attempt_lock(id.into(), &lock, &exact).await?,
                LockState::Held
            ));
            assert!(matches!(
                store.attempt_unlock(id.into(), &lock.id, &exact).await?,
                UnlockState::Available
            ));

            for pin in [
                check(version + 1, &hash).unwrap(),
                check(version, &"f".repeat(64)).unwrap(),
            ] {
                assert!(
                    store
                        .attempt_lock(id.into(), &lock, &pin)
                        .await
                        .unwrap_err()
                        .is::<ProposalHeadChanged>()
                );
                assert!(store.current_lock(id).await?.is_none());
            }
        }
        let exact = store
            .key
            .verify(
                id,
                &store
                    .key
                    .issue_pinned(id, Scope::ReadWrite, &job.principal(), version, &hash),
            )
            .unwrap();
        // Another lock holder posts different bytes with the same Terraform serial and lineage.
        let operator = store
            .key
            .verify(
                id,
                &store.key.issue(
                    id,
                    Scope::ReadWrite,
                    "operator:other",
                    terraform_credentials::RUNNER_TTL,
                ),
            )
            .unwrap();
        assert!(matches!(
            store.attempt_lock(id.into(), &lock, &operator).await?,
            LockState::Held
        ));
        let state = store.get(id).await?.unwrap();
        store
            .add(id, &lock.id, &format!("{state}\n"), &operator.principal)
            .await?;
        store.attempt_unlock(id.into(), &lock.id, &operator).await?;
        assert!(
            store
                .attempt_lock(id.into(), &lock, &exact)
                .await
                .unwrap_err()
                .is::<ProposalHeadChanged>()
        );
        assert!(store.current_lock(id).await?.is_none());
        Ok(())
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "set FOREST_TEST_OPENTOFU to OpenTofu 1.13.11 and provide the Forest test services"]
    async fn opentofu_proposal_plans_and_applies_with_separate_backend_credentials(
        db: PgPool,
    ) -> anyhow::Result<()> {
        use tempfile::tempdir;
        let (job, version, hash) = proposal_state(&db).await?;
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let mut config = crate::state::tests::base_config();
        config.terraform_external_host = format!("http://{}", listener.local_addr()?);
        let state = State::with_migrated_pool(
            config,
            std::sync::Arc::new(crate::dns::MockDnsResolver::new()),
            db,
        )
        .await?;
        let store = state.terraform_state_store();
        let server = tokio_util::task::AbortOnDropHandle::new(tokio::spawn(async move {
            axum::serve(listener, TerraformV1Server::router(state)).await
        }));

        let root = tempdir()?;
        std::fs::write(
            root.path().join("main.tf"),
            r#"
terraform {
  backend "http" {}
}
resource "terraform_data" "proof" {
  input = "saved-plan"
}
"#,
        )?;
        let tofu = std::env::var("FOREST_TEST_OPENTOFU")?;
        let id = "aws.fixture";
        let run = |scope, args: &[&str]| {
            let mut cmd = tokio::process::Command::new(&tofu);
            cmd.env_clear()
                .current_dir(root.path())
                .kill_on_drop(true)
                .args(args);
            proposal_backend(
                &mut cmd,
                &store,
                id,
                store
                    .key
                    .issue_pinned(id, scope, &job.principal(), version, &hash),
            );
            async move {
                let output =
                    tokio::time::timeout(std::time::Duration::from_secs(8), cmd.output()).await??;
                anyhow::ensure!(
                    output.status.success(),
                    "{}",
                    String::from_utf8_lossy(&output.stderr)
                );
                Ok::<_, anyhow::Error>(())
            }
        };
        run(Scope::Plan, &["init", "-input=false", "-no-color"]).await?;
        run(
            Scope::Plan,
            &["plan", "-input=false", "-no-color", "-out=proposal.tfplan"],
        )
        .await?;
        assert_eq!(store.version(id, 0).await?.unwrap().0, version);
        assert!(store.current_lock(id).await?.is_none());
        run(
            Scope::ReadWrite,
            &["apply", "-input=false", "-no-color", "proposal.tfplan"],
        )
        .await?;
        let (next, _, content) = store.version(id, 0).await?.unwrap();
        assert!(next > version);
        assert!(content.contains("saved-plan"));
        assert!(store.current_lock(id).await?.is_none());
        drop(server);
        Ok(())
    }

    #[test]
    fn short_clearance_refuses_an_apply_before_the_writer_is_resolved() {
        let now = chrono::Utc::now();
        let expiry = now + chrono::Duration::minutes(30);
        assert!(check_apply_window(expiry, now).is_ok());
        assert!(check_apply_window(expiry, now + chrono::Duration::milliseconds(1)).is_err());
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn aws_proposal_requires_its_own_parity_head_and_exact_saved_plan(
        db: PgPool,
    ) -> anyhow::Result<()> {
        assert_proposal_authority(db, "aws", "iam-core").await
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn iam_core_proposal_requires_its_own_parity_head_and_exact_saved_plan(
        db: PgPool,
    ) -> anyhow::Result<()> {
        assert_proposal_authority(db, "iam-core", "aws").await
    }

    async fn assert_proposal_authority(
        db: PgPool,
        root: &str,
        foreign: &str,
    ) -> anyhow::Result<()> {
        use forest_persistence::native_route::{proposal_authority, require_parity};
        use serde_json::json;
        use uuid::Uuid;
        let (proof, job) = intake_fixture(&db).await?;
        let mut conn = db.acquire().await?;
        let stage = format!("plan-{root}");
        let other_stage = format!("plan-{foreign}");
        let (project, dest, intent): (Uuid, Uuid, Uuid) = sqlx::query_as(
            "SELECT project_id, destination_id, release_intent_id FROM release_states WHERE release_id=$1"
        ).bind(proof.release).fetch_one(&mut *conn).await?;
        let route: Route = serde_json::from_value(json!({
            "project_id":project, "project":"test", "organisation":"example", "git_ref":"refs/heads/main",
            "environment_id":Uuid::now_v7(), "environment":root, "destination":root,
            "destination_id":dest, "pipeline_id":Uuid::now_v7(), "repository":"test",
            "approved":{"artifact_id":proof.release,"files":{},"commit":proof.git_sha,
                "proposal":{"state_version":2, "state_sha256":"44136fa355b3678a1146ad16f7e8649e94fb4fc21fe77e8310c060f61caaff8a",
                 "parity_sha256":proof.policy_sha256, "plan_version":1,"apply_version":1,
                 "parity_clearance":"{}", "parity_approval":"{}",
                 "expires_at":proof.cleared_until, "targets":[],"inputs":{},"plan_role_arns":{},
                 "apply_role_arns":{},"inline_policy_contracts":{}}}
        }))?;
        let contract = route.proposal().unwrap();
        let state = format!("{root}.{project}");
        sqlx::query("INSERT INTO terraform_states(id,state_id,content) VALUES (2,$1,'{}')")
            .bind(&state)
            .execute(&mut *conn)
            .await?;
        let plan = Uuid::now_v7();
        sqlx::query(
            "WITH a AS (
                INSERT INTO annotations(slug,artifact_id,metadata,source,context,project_id,ref)
                VALUES('parity',gen_random_uuid(),'{}','{}','{}',$1,'{}') RETURNING *
            ), i AS (
                INSERT INTO release_intents(artifact,annotation_id,project_id,stages,status)
                SELECT artifact_id,id,project_id,$2,'SUCCEEDED' FROM a RETURNING *
            )
            INSERT INTO release_states(release_id,release_intent_id,project_id,destination_id,artifact_id,status,mode,stage_id,plan_output)
            SELECT $3,id,project_id,$4,artifact,'FAILED','plan',$5,'matched' FROM i"
        ).bind(project).bind(json!({(&stage):{"native_intake":proof.policy_sha256,"native_destination":dest}}))
            .bind(plan).bind(dest).bind(&other_stage).execute(&mut *conn).await?;
        assert!(require_parity(&mut conn, &route, contract).await.is_err());
        sqlx::query("UPDATE release_states SET status='SUCCEEDED' WHERE release_id=$1")
            .bind(plan)
            .execute(&mut *conn)
            .await?;
        assert!(require_parity(&mut conn, &route, contract).await.is_err());
        sqlx::query("UPDATE release_states SET stage_id=$1 WHERE release_id=$2")
            .bind(&stage)
            .bind(plan)
            .execute(&mut *conn)
            .await?;
        require_parity(&mut conn, &route, contract).await?;
        sqlx::query("INSERT INTO terraform_states(id,state_id,content) VALUES (3,$1,'{}')")
            .bind(&state)
            .execute(&mut *conn)
            .await?;
        assert!(require_parity(&mut conn, &route, contract).await.is_err());

        let saved = Uuid::now_v7();
        sqlx::query("UPDATE release_states SET mode='deploy',stage_id=$2 WHERE release_id=$1")
            .bind(proof.release)
            .bind(format!("deploy-{root}"))
            .execute(&mut *conn)
            .await?;
        sqlx::query("UPDATE release_intents SET stage_states=$1 WHERE id=$2")
            .bind(json!({(&stage):{"release_ids":[saved]}}))
            .bind(intent)
            .execute(&mut *conn)
            .await?;
        sqlx::query(
            "INSERT INTO release_states(release_id,release_intent_id,project_id,destination_id,artifact_id,status,mode,stage_id,plan_output)
             VALUES($1,$2,$3,$4,$5,'SUCCEEDED','plan',$6,'digest A')"
        ).bind(saved).bind(intent).bind(project).bind(dest).bind(proof.release).bind(stage).execute(&mut *conn).await?;
        proposal_authority(
            &mut conn,
            proof.release,
            intent,
            &route,
            &job.job_id,
            "deploy",
            Some("digest A"),
        )
        .await?;
        assert!(
            proposal_authority(
                &mut conn,
                proof.release,
                intent,
                &route,
                &job.job_id,
                "deploy",
                Some("digest B")
            )
            .await
            .is_err()
        );
        Ok(())
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn an_operator_seed_binds_only_the_reviewed_head_to_its_explicit_owner(
        db: PgPool,
    ) -> anyhow::Result<()> {
        let (mut proof, job) = intake_fixture(&db).await?;
        let project: uuid::Uuid =
            sqlx::query_scalar("SELECT project_id FROM release_states WHERE release_id=$1")
                .bind(proof.release)
                .fetch_one(&db)
                .await?;
        proof.state_id = TerraformStateStore::legacy_state_id("dev", &project.to_string());
        sqlx::query("DELETE FROM terraform_state_bindings")
            .execute(&db)
            .await?;
        sqlx::query("UPDATE terraform_states SET state_id=$1")
            .bind(&proof.state_id)
            .execute(&db)
            .await?;
        sqlx::query("UPDATE terraform_state_locks SET state_id=$1")
            .bind(&proof.state_id)
            .execute(&db)
            .await?;
        sqlx::query("INSERT INTO organisations(id,name) VALUES(gen_random_uuid(),'example')")
            .execute(&db)
            .await?;
        sqlx::query("WITH e AS (
            INSERT INTO environments(id,organisation,name) VALUES(gen_random_uuid(),'example','dev') RETURNING id
        ) INSERT INTO destinations(id,name,environment,organisation,type_organisation,type_name,type_version,metadata,environment_id)
          SELECT r.destination_id,'example-dev','dev','example','forest','terraform',1,'{}',e.id
          FROM release_states r CROSS JOIN e WHERE r.release_id=$1")
            .bind(proof.release).execute(&db).await?;
        let stage = |id: &str, body: &str| {
            anyhow::ensure!(id == proof.state_id && body == "{}", "unexpected snapshot");
            Ok(())
        };
        let mut tx = db.begin().await?;
        assert!(
            TerraformStateStore::bind_seed(&mut tx, &proof, stage)
                .await
                .is_err()
        );
        let set_owner = "UPDATE destinations SET metadata=jsonb_build_object('forest_release_project_id',$1::uuid)";
        sqlx::query(set_owner)
            .bind(uuid::Uuid::now_v7())
            .execute(&mut *tx)
            .await?;
        assert!(
            TerraformStateStore::bind_seed(&mut tx, &proof, stage)
                .await
                .is_err()
        );
        sqlx::query(set_owner)
            .bind(project)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;

        let mut tx = db.begin().await?;
        assert!(
            TerraformStateStore::bind_seed(&mut tx, &proof, |_, _| anyhow::bail!("wrong digest"))
                .await
                .is_err()
        );
        tx.rollback().await?;
        let mut tx = db.begin().await?;
        assert!(
            TerraformStateStore::check_intake_lock(&mut tx, &job, &proof)
                .await
                .is_err()
        );
        TerraformStateStore::bind_seed(&mut tx, &proof, stage).await?;
        TerraformStateStore::check_intake_lock(&mut tx, &job, &proof).await?;
        tx.commit().await?;
        let mut tx = db.begin().await?;
        TerraformStateStore::bind_seed(&mut tx, &proof, stage).await?;
        sqlx::query("UPDATE terraform_state_bindings SET destination='elsewhere'")
            .execute(&mut *tx)
            .await?;
        assert!(
            TerraformStateStore::bind_seed(&mut tx, &proof, |_, _| panic!(
                "another owner's snapshot must never be staged"
            ))
            .await
            .is_err()
        );
        sqlx::query("INSERT INTO terraform_states(id,state_id,content) VALUES (2,$1,'{}')")
            .bind(&proof.state_id)
            .execute(&mut *tx)
            .await?;
        let changed = TerraformStateStore::bind_seed(&mut tx, &proof, stage)
            .await
            .unwrap_err();
        assert!(changed.to_string().contains("version changed"));
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_lost_monitor_or_aborted_plan_cannot_release_an_unconfirmed_worker(
        db: PgPool,
    ) -> anyhow::Result<()> {
        let (proof, job) = intake_fixture(&db).await?;
        let store = TerraformStateStore {
            db: db.clone(),
            key: CredentialKey::derive(b"isolated test"),
            stale_lock_after: std::time::Duration::ZERO,
            replica_gone_after: std::time::Duration::ZERO,
            external_url: String::new(),
        };
        let other = Verified {
            scope: Scope::ReadWrite,
            principal: "operator:other".into(),
            expires_at: 0,
            head: None,
        };
        let lock = LockInfo {
            id: "competing".into(),
            ..Default::default()
        };
        for abort in [false, true] {
            let mut monitor = db.acquire().await?;
            let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
                .fetch_one(&mut *monitor)
                .await?;
            let mut child = tokio::process::Command::new("/bin/sh")
                .env_clear()
                .args(["-ec", "echo ready; exec /usr/bin/sleep 60"])
                .kill_on_drop(true)
                .stdout(Stdio::piped())
                .spawn()?;
            let mut ready = String::new();
            BufReader::new(child.stdout.take().unwrap())
                .read_line(&mut ready)
                .await?;
            assert_eq!(ready, "ready\n");
            if abort {
                let owner = job.clone();
                let task = tokio::spawn(async move {
                    wait_for_intake_child(
                        &mut monitor,
                        &owner,
                        child_deadline(proof.cleared_until)?,
                        &mut child,
                    )
                    .await
                });
                task.abort();
                assert!(task.await.unwrap_err().is_cancelled());
            } else {
                let closed: bool = sqlx::query_scalar("SELECT pg_terminate_backend($1, 2000)")
                    .bind(pid)
                    .fetch_one(&db)
                    .await?;
                assert!(closed);
                assert!(
                    store
                        .force_unlock(&proof.state_id)
                        .await
                        .unwrap_err()
                        .is::<IntakeHeld>()
                );
                assert!(child.try_wait()?.is_none());
                assert!(
                    wait_for_intake_child(
                        &mut monitor,
                        &job,
                        child_deadline(proof.cleared_until)?,
                        &mut child
                    )
                    .await
                    .is_err()
                );
                assert!(child.try_wait()?.is_some());
            }
            assert!(
                store
                    .force_unlock(&proof.state_id)
                    .await
                    .unwrap_err()
                    .is::<IntakeHeld>()
            );
            assert!(matches!(
                store
                    .attempt_lock(proof.state_id.clone(), &lock, &other)
                    .await?,
                LockState::Wait
            ));
            let report: Option<String> =
                sqlx::query_scalar("SELECT plan_output FROM release_states WHERE release_id=$1")
                    .bind(proof.release)
                    .fetch_one(&db)
                    .await?;
            assert!(report.is_none());
        }
        Ok(())
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn a_live_lease_cannot_extend_a_worker_clearance(db: PgPool) -> anyhow::Result<()> {
        let (proof, job) = intake_fixture(&db).await?;
        let mut conn = db.acquire().await?;
        let dir = tempfile::tempdir()?;
        let marker = dir.path().join("launched");
        let mut command = tokio::process::Command::new("touch");
        command.arg(&marker);
        let expired = run_intake_child(
            &mut conn,
            db.begin().await?,
            &job,
            chrono::Utc::now(),
            command,
        )
        .await
        .unwrap_err();
        assert!(
            expired.to_string().contains("clearance expired"),
            "{expired}"
        );
        assert!(!marker.exists());
        let mut child = tokio::process::Command::new("sleep")
            .arg("60")
            .kill_on_drop(true)
            .spawn()?;
        let worker_until = chrono::Utc::now() + chrono::Duration::milliseconds(100);
        let deadline = child_deadline(proof.cleared_until.min(worker_until))?;
        let expired = tokio::time::timeout(
            std::time::Duration::from_secs(3),
            wait_for_intake_child(&mut conn, &job, deadline, &mut child),
        )
        .await?
        .unwrap_err();
        assert!(
            expired.to_string().contains("clearance expired"),
            "{expired}"
        );
        assert!(!child.try_wait()?.expect("reaped on expiry").success());
        check_child_lease(&mut conn, &job).await?;
        proof.check_authority(&mut conn, &job).await?;
        Ok(())
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn intake_proof_dies_with_the_lock_head_lease_or_approved_commit(
        db: PgPool,
    ) -> anyhow::Result<()> {
        let (proof, job) = intake_fixture(&db).await?;
        let mut conn = db.acquire().await?;
        proof.check_authority(&mut conn, &job).await?;
        Intake::check_deadline(&mut conn, &job).await?;
        let mut pin = db.begin().await?;
        TerraformStateStore::check_intake_lock(&mut pin, &job, &proof).await?;
        let mut competing = db.begin().await?;
        let refused =
            sqlx::query("SELECT 1 FROM terraform_state_locks WHERE state_id=$1 FOR UPDATE NOWAIT")
                .bind(&proof.state_id)
                .execute(&mut *competing)
                .await
                .unwrap_err();
        assert_eq!(
            refused.as_database_error().unwrap().code().as_deref(),
            Some("55P03")
        );
        competing.rollback().await?;
        let (_, _, content) =
            TerraformStateStore::version_in(&mut pin, &proof.state_id, proof.version)
                .await?
                .unwrap();
        assert_eq!(content, "{}");
        assert!(
            TerraformStateStore::version_in(&mut pin, &proof.state_id, proof.version + 1)
                .await?
                .is_none()
        );
        let mut child = tokio::process::Command::new("sleep")
            .arg("60")
            .kill_on_drop(true)
            .spawn()?;
        sqlx::query("UPDATE release_jobs SET leased_until=clock_timestamp() WHERE id=$1")
            .bind(&job.job_id)
            .execute(&mut *conn)
            .await?;
        let lost = wait_for_intake_child(
            &mut pin,
            &job,
            child_deadline(proof.cleared_until)?,
            &mut child,
        )
        .await
        .unwrap_err();
        assert!(lost.to_string().contains("lost its lease"), "{lost}");
        assert!(!child.try_wait()?.expect("reaped before unlock").success());
        let dir = tempfile::tempdir()?;
        let marker = dir.path().join("launched");
        let mut command = tokio::process::Command::new("touch");
        command.arg(&marker);
        let refused = run_intake_child(
            &mut pin,
            db.begin().await?,
            &job,
            proof.cleared_until,
            command,
        )
        .await
        .unwrap_err();
        assert!(refused.to_string().contains("lost its lease"));
        assert!(!marker.exists());
        pin.rollback().await?;
        sqlx::query("UPDATE release_jobs SET leased_until=clock_timestamp()+interval '1 minute' WHERE id=$1")
            .bind(&job.job_id).execute(&mut *conn).await?;
        let missing =
            crate::secrets::check_reader_grants(&mut conn, &proof.organisation, &proof.grants)
                .await
                .unwrap_err();
        assert!(
            missing
                .to_string()
                .contains("missing native preview grants")
        );
        for (change, expected) in [
            ("DELETE FROM terraform_state_bindings", "missing plaintext"),
            (
                "UPDATE terraform_state_bindings SET organisation='other'",
                "missing plaintext",
            ),
            ("UPDATE release_jobs SET attempt=2", "authority changed"),
            ("DELETE FROM terraform_state_locks", "no longer owns"),
            (
                "UPDATE terraform_state_locks SET principal='someone else'",
                "no longer owns",
            ),
            (
                "INSERT INTO terraform_states(id,state_id,content) VALUES (2,'dev.fixture','{}')",
                "version changed",
            ),
            (
                "UPDATE release_jobs SET leased_until=clock_timestamp()",
                "lease expired",
            ),
            ("UPDATE annotations SET ref='{}'", "authority changed"),
            (
                "UPDATE release_intents SET status='CANCELLED'",
                "authority changed",
            ),
        ] {
            use sqlx::Acquire;
            let mut tx = conn.begin().await?;
            sqlx::query(change).execute(&mut *tx).await?;
            let error = async {
                proof.check_authority(&mut tx, &job).await?;
                Intake::check_deadline(&mut tx, &job).await
            }
            .await
            .unwrap_err();
            assert!(error.to_string().contains(expected), "{error}");
            tx.rollback().await?;
        }
        Ok(())
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn native_intake_reads_only_unenrolled_locators(db: PgPool) -> anyhow::Result<()> {
        let (proof, job) = intake_fixture(&db).await?;
        let binding = sqlx::query_scalar::<_, uuid::Uuid>(
            "WITH scope AS (
                 INSERT INTO terraform_protected_scopes (
                     scope_id, organisation_id, environment_id, project_id, destination_id,
                     class, writer_generation
                 ) VALUES (
                     repeat('a', 64), gen_random_uuid(), gen_random_uuid(), gen_random_uuid(),
                     gen_random_uuid(), 'nonprod', gen_random_uuid()
                 ) RETURNING binding_id
             )
             INSERT INTO terraform_protected_locators (state_id, binding_id)
             SELECT 'other.fixture', binding_id FROM scope RETURNING binding_id",
        )
        .fetch_one(&db)
        .await?;

        // An enrolled locator elsewhere must not disable verified legacy intake.
        let mut tx = db.begin().await?;
        TerraformStateStore::check_intake_lock(&mut tx, &job, &proof).await?;
        let (_, _, content) =
            TerraformStateStore::version_in(&mut tx, &proof.state_id, proof.version)
                .await?
                .context("missing legacy fixture version")?;
        assert_eq!(content, "{}");
        tx.commit().await?;

        let enroll = || {
            sqlx::query(
                "INSERT INTO terraform_protected_locators (state_id, binding_id) VALUES ($1, $2)",
            )
            .bind(&proof.state_id)
            .bind(binding)
        };
        let refused = enroll().execute(&db).await.unwrap_err();
        assert_eq!(
            refused
                .as_database_error()
                .and_then(|error| error.code())
                .as_deref(),
            Some("55P03"),
            "enrollment must refuse a live native intake lock"
        );
        sqlx::query("DELETE FROM terraform_state_locks WHERE state_id = $1")
            .bind(&proof.state_id)
            .execute(&db)
            .await?;
        enroll().execute(&db).await?;

        for status in ["held", "reconciled"] {
            let mut tx = db.begin().await?;
            sqlx::query("UPDATE terraform_protected_scopes SET status = $1 WHERE binding_id = $2")
                .bind(status)
                .bind(binding)
                .execute(&mut *tx)
                .await?;
            assert!(
                TerraformStateStore::check_intake_lock(&mut tx, &job, &proof)
                    .await
                    .unwrap_err()
                    .is::<ProtectedStateHeld>(),
                "{status} must refuse native intake"
            );
            assert!(
                TerraformStateStore::version_in(&mut tx, &proof.state_id, proof.version)
                    .await
                    .unwrap_err()
                    .is::<ProtectedStateHeld>(),
                "{status} must not return legacy bytes"
            );
            tx.rollback().await?;
        }
        Ok(())
    }

    #[test]
    fn a_re_plan_counts_resource_and_output_changes_but_not_no_ops_or_reads() {
        let plan = serde_json::json!({
            "resource_changes": [
                {"address": "aws_ecs_service.app", "change": {"actions": ["update"]}},
                {"address": "aws_s3_bucket.logs", "change": {"actions": ["no-op"]}},
                {"address": "data.aws_caller_identity.me", "change": {"actions": ["read"]}},
                {"address": "aws_iam_role.task", "change": {"actions": ["delete", "create"]}}
            ],
            "output_changes": {
                "url": {"actions": ["update"]},
                "arn": {"actions": ["no-op"]}
            }
        });
        assert_eq!(pending_changes(&plan), 3);
        assert_eq!(pending_changes(&serde_json::json!({})), 0);
    }

    #[test]
    fn provider_installation_is_left_to_terraform_without_a_mirror_or_bundle() {
        assert_eq!(provider_installation(None, None), None);
    }

    #[test]
    fn provider_installation_keeps_the_network_mirror_alone_when_nothing_is_bundled() {
        assert_eq!(
            provider_installation(None, Some("https://mirror.test/")).unwrap(),
            "provider_installation {\n  network_mirror {\n    url = \"https://mirror.test/\"\n  }\n}\n"
        );
    }

    #[test]
    fn provider_installation_takes_bundled_providers_from_the_image() {
        let dir = std::path::Path::new("/usr/local/share/forest/terraform-providers");
        assert_eq!(
            provider_installation(Some(dir), None).unwrap(),
            "provider_installation {\n  filesystem_mirror {\n    path    = \"/usr/local/share/forest/terraform-providers\"\n    include = [\"registry.terraform.io/understory-io/forest\"]\n  }\n  direct {\n    exclude = [\"registry.terraform.io/understory-io/forest\"]\n  }\n}\n"
        );
        assert!(
            provider_installation(Some(dir), Some("https://mirror.test/"))
                .unwrap()
                .contains("  network_mirror {\n    url = \"https://mirror.test/\"\n    exclude = [\"registry.terraform.io/understory-io/forest\"]\n  }\n")
        );
    }
    use forest_models::DestinationType;
    use std::collections::HashMap;

    pub(super) fn destination_with(metadata: &[(&str, &str)]) -> Destination {
        Destination {
            organisation: "understory".into(),
            name: "dev/eu-west-1/infrastructure-platform".into(),
            environment: "platform-dev".into(),
            metadata: metadata
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            sensitive_keys: vec![],
            destination_type: DestinationType {
                organisation: "forest".into(),
                name: "terraform".into(),
                version: 1,
                description: String::new(),
                fields: vec![],
            },
        }
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn terraform_phase_credentials_never_resolve_or_forward_the_other_phase(db: PgPool) {
        use crate::{
            secret_refs::{TerraformPhase, require_phase, resolve_for_phase},
            secrets::{KeyConfig, SecretSettings, SecretStore},
        };

        const PLAN_ROLES: &str = r#"{"111111111111":"arn:aws:iam::111111111111:role/Plan"}"#;
        const APPLY_ROLES: &str = r#"{"111111111111":"arn:aws:iam::111111111111:role/Apply"}"#;
        let events = mire::EventStore::new(db.clone());
        events.migrate().await.unwrap();
        sqlx::query(
            "INSERT INTO organisations (id, name) VALUES (gen_random_uuid(), 'understory')",
        )
        .execute(&db)
        .await
        .unwrap();
        let store = SecretStore::new(
            db.clone(),
            events,
            Some(KeyConfig::Local {
                master_key: zeroize::Zeroizing::new(vec![1; 32]),
            }),
        );
        let mut destination = destination_with(&[
            (
                "forest_plan_secret",
                "secret://understory/forest-iac-aws-plan",
            ),
            (
                "forest_apply_secret",
                "secret://understory/forest-iac-aws-apply",
            ),
            (
                "forest_plan_provider_env",
                r#"{"MAILGUN_API_KEY":"secret://understory/plan-token","ACME_REGION":"eu"}"#,
            ),
            ("forest_plan_role_arns", PLAN_ROLES),
            ("forest_apply_role_arns", APPLY_ROLES),
            ("forest_github_source", "{}"),
        ]);
        destination.name = "aws".into();
        let policy = format!("destination:{}", destination.name);
        let set = |name, value, policy| {
            store.set_with(
                "understory",
                name,
                value,
                SecretSettings {
                    policy: Some(policy),
                    ..Default::default()
                },
                "test",
            )
        };
        set(
            "forest-iac-aws-plan",
            r#"{"access_key_id":"fake-plan-id","secret_access_key":"fake-plan-key"}"#,
            vec![policy.clone()],
        )
        .await
        .unwrap();
        for other in ["other", "aws*"] {
            assert!(matches!(
                store
                    .resolve_for_terraform(
                        "understory",
                        "forest-iac-aws-plan",
                        "split:other",
                        other
                    )
                    .await,
                Err(crate::secrets::SecretError::Denied { .. })
            ));
        }
        set("plan-token", "fake-mailgun-token", vec![policy.clone()])
            .await
            .unwrap();

        let dir = tempfile::tempdir().unwrap();
        let env = RunEnv::default();
        for (phase, wrong, id, key, roles, token) in [
            (
                TerraformPhase::Plan,
                TerraformPhase::Apply,
                "fake-plan-id",
                "fake-plan-key",
                PLAN_ROLES,
                Some("fake-mailgun-token"),
            ),
            (
                TerraformPhase::Apply,
                TerraformPhase::Plan,
                "fake-apply-id",
                "fake-apply-key",
                APPLY_ROLES,
                None,
            ),
        ] {
            if phase == TerraformPhase::Apply {
                // Refuse an overbroad grant, even though its policy includes this destination.
                let value =
                    r#"{"access_key_id":"fake-apply-id","secret_access_key":"fake-apply-key"}"#;
                set(
                    "forest-iac-aws-apply",
                    value,
                    vec![policy.clone(), "project:infra".into()],
                )
                .await
                .unwrap();
                let result =
                    resolve_for_phase(&store, &mut destination, Some("infra"), "split:test", phase)
                        .await;
                assert!(matches!(result, Err(error) if error.to_string().contains("use policy")));
                set(
                    "forest-iac-aws-apply",
                    r#"{"access_key_id":"fake-bad-json-value","secret_access_key":false}"#,
                    vec![policy.clone()],
                )
                .await
                .unwrap();
                let result = resolve_for_phase(
                    &store,
                    &mut destination,
                    Some("infra"),
                    "split:malformed",
                    phase,
                )
                .await;
                assert!(
                    matches!(result, Err(error) if error.to_string().contains("non-empty") && !error.to_string().contains("fake-bad-json-value"))
                );
                set("forest-iac-aws-apply", value, vec![policy.clone()])
                    .await
                    .unwrap();
                // Reconciliation or plan refs are no longer usable; deploy must not read them.
                store
                    .delete("understory", "forest-iac-aws-plan", "test")
                    .await
                    .unwrap();
                store
                    .delete("understory", "plan-token", "test")
                    .await
                    .unwrap();
            }
            if phase == TerraformPhase::Plan {
                let name = std::mem::replace(&mut destination.name, "wrong-destination".into());
                let result = resolve_for_phase(
                    &store,
                    &mut destination,
                    Some("infra"),
                    "split:wrong-destination",
                    phase,
                )
                .await;
                assert!(matches!(result, Err(error) if error.to_string().contains("use policy")));
                destination.name = name;
            }
            let resolved =
                resolve_for_phase(&store, &mut destination, Some("infra"), "split:test", phase)
                    .await
                    .unwrap();
            assert_eq!(resolved.masks.apply(&format!("{id} {key}")), "*** ***");
            resolved
                .scope(async {
                    require_phase(&destination.metadata, phase).unwrap();
                    assert!(require_phase(&destination.metadata, wrong).is_err());
                    let child = command(&destination, dir.path(), &env).await;
                    let vars: BTreeMap<_, _> = child
                        .as_std()
                        .get_envs()
                        .filter_map(|(name, value)| Some((name.to_str()?, value?.to_str()?)))
                        .collect();
                    assert!(vars.get("AWS_ACCESS_KEY_ID") == Some(&id));
                    assert!(vars.get("AWS_SECRET_ACCESS_KEY") == Some(&key));
                    assert!(vars.get("MAILGUN_API_KEY").copied() == token);
                    assert_eq!(vars.get("ACME_REGION").copied(), token.map(|_| "eu"));
                    assert!(
                        vars.keys()
                            .filter(|name| !matches!(**name, "MAILGUN_API_KEY" | "ACME_REGION"))
                            .all(|name| forest_domain::provider_env::reserved(
                                &name.to_ascii_uppercase()
                            )),
                        "provider environment could replace a runner variable: {:?}",
                        vars.keys().collect::<Vec<_>>()
                    );
                    assert_eq!(vars.get("TF_VAR_forest_role_arns"), Some(&roles));
                    assert_eq!(vars.get("AWS_EC2_METADATA_DISABLED"), Some(&"true"));
                    assert_eq!(vars.get("AWS_SHARED_CREDENTIALS_FILE"), Some(&"/dev/null"));
                    assert!(
                        !vars
                            .keys()
                            .any(|name| name.starts_with("TF_VAR_forest_plan_")
                                || name.starts_with("TF_VAR_forest_apply_")
                                || name.starts_with("AWS_CONTAINER_")
                                || matches!(
                                    *name,
                                    "TF_VAR_forest_github_source"
                                        | "AWS_PROFILE"
                                        | "AWS_SESSION_TOKEN"
                                ))
                    );
                })
                .await;
            assert!(require_phase(&destination.metadata, phase).is_err());
        }
        let resolves: Vec<String> = sqlx::query_scalar(
            "SELECT resource_id FROM org_events WHERE organisation = 'understory' AND action = 'resolved'
             AND metadata->>'purpose' = 'split:test' ORDER BY sequence"
        ).fetch_all(&db).await.unwrap();
        assert_eq!(
            resolves,
            ["forest-iac-aws-plan", "plan-token", "forest-iac-aws-apply"]
        );
    }

    #[cfg(target_os = "linux")]
    #[sqlx::test(migrations = "./migrations")]
    async fn private_inputs_are_reloaded_for_apply_and_absent_from_the_saved_plan_and_state(
        db: PgPool,
    ) -> anyhow::Result<()> {
        use crate::{
            secret_refs::{TerraformPhase, resolve_for_phase},
            secrets::{KeyConfig, SecretSettings, SecretStore},
        };

        let _exe = TERRAFORM_EXE_LOCK.lock().await;
        let events = mire::EventStore::new(db.clone());
        events.migrate().await?;
        sqlx::query(
            "INSERT INTO organisations (id, name) VALUES (gen_random_uuid(), 'understory')",
        )
        .execute(&db)
        .await?;
        let store = SecretStore::new(
            db.clone(),
            events,
            Some(KeyConfig::Local {
                master_key: zeroize::Zeroizing::new(vec![1; 32]),
            }),
        );
        let mut destination = destination_with(&[
            ("forest_github_source", "{}"),
            (
                "forest_plan_secret",
                "secret://understory/forest-iac-core-dev-plan",
            ),
            (
                "forest_apply_secret",
                "secret://understory/forest-iac-core-dev-apply",
            ),
            (
                "forest_plan_provider_env",
                r#"{"ALGOLIA_API_KEY":"secret://understory/forest-algolia-core-dev-plan#api_key","MAILGUN_API_KEY":"secret://understory/mailgun-read-token"}"#,
            ),
            (
                "forest_plan_private_inputs_secret",
                "secret://understory/forest-core-dev-inputs-plan",
            ),
            (
                "forest_apply_private_inputs_secret",
                "secret://understory/forest-core-dev-inputs-apply",
            ),
            (
                "forest_apply_provider_env",
                r#"{"ALGOLIA_API_KEY":"secret://understory/forest-algolia-core-dev-apply#api_key"}"#,
            ),
        ]);
        destination.name = "core-dev".into();
        let set = |name, value, policy: &str| {
            store.set_with(
                "understory",
                name,
                value,
                SecretSettings {
                    policy: Some(vec![policy.into()]),
                    ..Default::default()
                },
                "test",
            )
        };
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        tokio::fs::write(
            root.join("main.tf"),
            r#"
variable "payload" {
  type = object({ token = string })
  ephemeral = true
  sensitive = true
}
resource "terraform_data" "fixture" {
  provisioner "local-exec" {
    command = "printf '%s' \"$PAYLOAD\" > applied"
    environment = { PAYLOAD = var.payload.token }
  }
}
"#,
        )
        .await?;
        let logger = DestinationLogger::detached();
        let env = RunEnv::default();
        for (grant, json) in [
            (
                "forest-iac-core-dev-plan",
                r#"{"access_key_id":"test-reader-id","secret_access_key":"test-reader-key"}"#,
            ),
            (
                "forest-iac-core-dev-apply",
                r#"{"access_key_id":"test-writer-id","secret_access_key":"test-writer-key"}"#,
            ),
            (
                "forest-algolia-core-dev-plan",
                r#"{"api_key":"test-normal-plan-key"}"#,
            ),
            (
                "forest-core-dev-inputs-plan",
                r#"{"payload":{"token":"plan-secret-fixture"}} "#,
            ),
            ("mailgun-read-token", "synthetic-mailgun-read"),
            (
                "forest-core-dev-inputs-apply",
                r#"{"payload":{"token":"initial-apply-input-fixture"}}"#,
            ),
            (
                "forest-algolia-core-dev-apply",
                r#"{"api_key":"provider-secret-fixture","app_id":"public-id"}"#,
            ),
        ] {
            set(grant, json, "destination:core-dev").await?;
        }
        let plan = resolve_for_phase(
            &store,
            &mut destination,
            None,
            "private:test",
            TerraformPhase::Plan,
        )
        .await?;
        let default_preview = resolve_for_phase(
            &store,
            &mut destination,
            None,
            "private:preview-with-plan-grants",
            TerraformPhase::Preview,
        )
        .await?;
        default_preview
            .scope(async {
                let child = command(&destination, root, &env).await;
                assert!(child.as_std().get_envs().any(|(key, value)| {
                    key == "ALGOLIA_API_KEY" && value.is_some_and(|v| v == "test-normal-plan-key")
                }));
                assert!(child.as_std().get_envs().any(|(key, value)| {
                    key == "MAILGUN_API_KEY" && value.is_some_and(|v| v == "synthetic-mailgun-read")
                }));
                let inputs =
                    crate::secret_refs::stage_phase_inputs(&destination, root, Some("plan"), true)
                        .await?
                        .unwrap();
                assert!(
                    tokio::fs::read_to_string(inputs.path())
                        .await?
                        .contains("plan-secret-fixture")
                );
                tokio::fs::write(root.join(LOCK_FILE), "# fixture lock\n").await?;
                let (report, _) =
                    proposed::plan_on_snapshot(&logger, &destination, root, &env).await?;
                assert!(report.pointer("/variables/payload").is_none());
                tokio::fs::remove_file(root.join(PLAN_FILE)).await?;
                Ok::<_, anyhow::Error>(())
            })
            .await?;

        let preview_key = "forest_preview_private_inputs_secret";
        destination.metadata.insert(
            preview_key.into(),
            "secret://understory/forest-core-dev-inputs-preview".into(),
        );
        set(
            "forest-core-dev-inputs-preview",
            r#"{"payload":{"token":"preview-input-fixture"}}"#,
            "destination:core-dev",
        )
        .await?;
        destination.metadata.insert(
            "forest_preview_provider_env".into(),
            r#"{"ALGOLIA_API_KEY":"secret://understory/forest-algolia-core-dev-preview#api_key","MAILGUN_API_KEY":"secret://understory/mailgun-read-token"}"#
                .into(),
        );
        set(
            "forest-algolia-core-dev-preview",
            r#"{"api_key":"test-preview-key"}"#,
            "destination:core-dev",
        )
        .await?;
        let preview = resolve_for_phase(
            &store,
            &mut destination,
            None,
            "private:preview",
            TerraformPhase::Preview,
        )
        .await?;
        preview            .scope(async {
                let child = command(&destination, root, &env).await;
                let values: BTreeMap<_, _> = child.as_std().get_envs().collect();
                assert_eq!(values.get(std::ffi::OsStr::new("AWS_ACCESS_KEY_ID")).copied().flatten(), Some(std::ffi::OsStr::new("test-reader-id")));
                assert_eq!(values.get(std::ffi::OsStr::new("ALGOLIA_API_KEY")).copied().flatten(), Some(std::ffi::OsStr::new("test-preview-key")));
                let mismatch =
                    run_command_status(&logger, &destination, root, &env, &["plan"]).await;
            assert!(matches!(mismatch, Err(error) if error.to_string().contains("matching credential scope")));
            tokio::fs::write(root.join(LOCK_FILE), "# fixture lock\n").await?;
            let (report, _) =
                proposed::plan_on_snapshot(&logger, &destination, root, &env).await?;
            assert!(report.pointer("/variables/payload").is_none());
            Ok::<_, anyhow::Error>(())
        }).await?;
        for (purpose, provider, inputs) in [
            (
                "private:preview-with-plan-grants",
                "forest-algolia-core-dev-plan",
                "forest-core-dev-inputs-plan",
            ),
            (
                "private:preview",
                "forest-algolia-core-dev-preview",
                "forest-core-dev-inputs-preview",
            ),
        ] {
            let grants: Vec<String> = sqlx::query_scalar(
                "SELECT resource_id FROM org_events
                 WHERE organisation = 'understory' AND action = 'resolved'
                   AND metadata->>'purpose' = $1 ORDER BY sequence",
            )
            .bind(purpose)
            .fetch_all(&db)
            .await?;
            assert_eq!(
                grants,
                [
                    "forest-iac-core-dev-plan",
                    provider,
                    "mailgun-read-token",
                    inputs
                ]
            );
        }
        tokio::fs::remove_file(root.join(PLAN_FILE)).await?;
        tokio::fs::remove_file(root.join(LOCK_FILE)).await?;
        plan.scope(async {
            init(&logger, &destination, root, &env).await?;
            tokio::fs::write(
                root.join("override.tf.json"),
                r#"{"variable":{"payload":{"ephemeral":false,"sensitive":true}}}"#,
            )
            .await?;
            let args = ["plan", "-input=false", "-out", PLAN_FILE];
            let fault = run_command(&logger, &destination, root, &env, &args)
                .await
                .unwrap_err();
            assert!(fault.to_string().contains("ephemeral = true"));
            assert!(!root.join(PLAN_FILE).exists());
            tokio::fs::remove_file(root.join("override.tf.json")).await?;
            let (code, output) =
                run_command_status(&logger, &destination, root, &env, &args).await?;
            assert_eq!(code, 0);
            assert_eq!(output, "Terraform output withheld for private inputs.");
            let plan_json = show_plan(&destination, root, &env).await?;
            assert!(plan_json.pointer("/variables/payload").is_none());
            let bytes = tokio::fs::read(root.join(PLAN_FILE)).await?;
            let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes))?;
            let needle = b"plan-secret-fixture";
            for i in 0..archive.len() {
                let mut bytes = Vec::new();
                std::io::Read::read_to_end(&mut archive.by_index(i)?, &mut bytes)?;
                assert!(!bytes.windows(needle.len()).any(|window| window == needle));
            }
            Ok::<_, anyhow::Error>(())
        })
        .await?;

        store
            .delete("understory", "forest-core-dev-inputs-plan", "test")
            .await?;
        set(
            "forest-core-dev-inputs-apply",
            r#"{"payload":{"token":"wrong-scope"}}"#,
            "destination:other",
        )
        .await?;
        assert!(
            resolve_for_phase(
                &store,
                &mut destination,
                None,
                "private:other",
                TerraformPhase::Apply
            )
            .await
            .is_err()
        );
        set(
            "forest-core-dev-inputs-apply",
            r#"{"payload":{"token":"apply-secret-fixture${literal}"}}"#,
            "destination:core-dev",
        )
        .await?;
        let apply = resolve_for_phase(
            &store,
            &mut destination,
            None,
            "private:test",
            TerraformPhase::Apply,
        )
        .await?;
        apply
            .scope(async {
                let child = command(&destination, root, &env).await;
                assert!(child.as_std().get_envs().any(|(key, value)| {
                    key == "ALGOLIA_API_KEY"
                        && value.is_some_and(|value| value == "provider-secret-fixture")
                }));
                run_command(
                    &logger,
                    &destination,
                    root,
                    &env,
                    &["apply", "-input=false", PLAN_FILE],
                )
                .await
            })
            .await?;
        assert_eq!(
            tokio::fs::read_to_string(root.join("applied")).await?,
            "apply-secret-fixture${literal}"
        );
        assert!(
            !tokio::fs::read_to_string(root.join("terraform.tfstate"))
                .await?
                .contains("apply-secret-fixture")
        );
        Ok(())
    }

    #[test]
    fn validation_stage_decodes_pinned_zip_envelopes() {
        let raw = b"PKopaque";
        let wire =
            forest_manifest::native_asset::encode_zip("asset.zip", raw).expect("encode asset");
        let path = std::path::Path::new("shared/^shared$/forest/terraform@1/asset.zip");
        assert_eq!(
            staged_bytes(path, &wire, true, false, false)
                .unwrap()
                .as_ref(),
            raw.as_slice()
        );
        assert_eq!(
            staged_bytes(path, "raw text", true, false, false)
                .unwrap()
                .as_ref(),
            b"raw text".as_slice()
        );
        assert!(staged_bytes(path, "raw text", true, true, false).is_err());
        assert_eq!(
            staged_bytes(path, "raw text", false, false, false)
                .unwrap()
                .as_ref(),
            b"raw text".as_slice()
        );
    }

    #[test]
    fn normal_and_verified_deployments_materialize_the_same_opaque_source_bytes() {
        let path = std::path::Path::new("prod/^example$/forest/terraform@1/assets/icon.png");
        let bytes = [0x89, b'P', b'N', b'G', 0x00, 0xff];
        let wire = forest_manifest::native_asset::encode_source("assets/icon.png", bytes.to_vec())
            .unwrap();
        assert_eq!(
            staged_bytes(path, &wire, true, true, true)
                .unwrap()
                .as_ref(),
            bytes
        );
        assert_eq!(
            staged_bytes(path, &wire, false, false, true)
                .unwrap()
                .as_ref(),
            bytes
        );
        let literal = "forest-source-binary-v1:4142";
        assert_eq!(
            staged_bytes(path, literal, false, false, false)
                .unwrap()
                .as_ref(),
            literal.as_bytes()
        );
        assert!(
            staged_bytes(
                std::path::Path::new("prod/^example$/forest/terraform@1/../bad"),
                &wire,
                true,
                true,
                true
            )
            .is_err()
        );
    }

    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    #[tokio::test]
    async fn validation_only_runner_uses_the_normal_worker_without_state() {
        let _exe = TERRAFORM_EXE_LOCK.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let main = dir.path().join("main.tf");
        std::fs::write(
            &main,
            r#"terraform { required_version = ">= 1.0" }
output "ok" { value = 1 }
"#,
        )
        .unwrap();
        let destination = destination_with(&[("terraform_lock_file", "require")]);
        let env = RunEnv::default();

        let error = validate_root(&destination, dir.path(), &env)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("has no .terraform.lock.hcl"));

        std::fs::write(dir.path().join(LOCK_FILE), "# no providers").unwrap();
        let report = validate_root(&destination, dir.path(), &env).await.unwrap();
        assert!(report.valid);
        assert_eq!(report.error_count, 0);
        assert!(!dir.path().join("terraform.tfstate").exists());

        std::fs::write(
            &main,
            r#"output "bad" { value = missing.value }
"#,
        )
        .unwrap();
        let report = validate_root(&destination, dir.path(), &env).await.unwrap();
        assert!(!report.valid);
        assert!(report.error_count > 0);
    }

    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    #[tokio::test]
    async fn a_mirrored_engine_plans_applies_and_checks_drift_with_the_approved_lock() {
        use sha2::{Digest, Sha256};
        let _exe = TERRAFORM_EXE_LOCK.lock().await;
        let mirror = tempfile::tempdir().unwrap();
        let tofu = std::env::split_paths(&std::env::var_os("PATH").unwrap())
            .map(|dir| dir.join("tofu"))
            .find(|path| path.is_file())
            .expect("tofu on PATH");
        let mut hash = Sha256::new();
        std::io::copy(&mut std::fs::File::open(&tofu).unwrap(), &mut hash).unwrap();
        let digest = format!("{:x}", hash.finalize());
        let release = mirror.path().join("sha256").join(&digest);
        std::fs::create_dir_all(&release).unwrap();
        std::os::unix::fs::symlink(tofu.canonicalize().unwrap(), release.join("tofu")).unwrap();
        let output = std::process::Command::new(&tofu)
            .args(["version", "-json"])
            .output()
            .unwrap();
        let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        let version = report["terraform_version"].as_str().unwrap();
        let versions = mirror.path().join("versions");
        std::fs::create_dir(&versions).unwrap();
        std::fs::write(versions.join(version), &digest).unwrap();
        let id = uuid::Uuid::now_v7();
        let pin =
            serde_json::json!([{"project_id":id, "environment":"platform-dev", "version":version}])
                .to_string();
        let dest = destination_with(&[(PROFILE_KEY, &pin)]);
        let engine = OpenTofu::select(mirror.path(), Some(&pin), id, &dest.environment)
            .await
            .unwrap();
        assert!(engine.is_some());
        let env = RunEnv {
            engine,
            ..Default::default()
        };
        let logger = DestinationLogger::detached();
        let state = tempfile::tempdir().unwrap();
        let (root, dirs) = lay_out(state.path(), "approved");
        let err = init(&logger, &dest, &dirs[0], &env).await.unwrap_err();
        assert!(err.to_string().contains("has no .terraform.lock.hcl"));
        let lock = "# no providers\n";
        std::fs::write(dirs[0].join(LOCK_FILE), lock).unwrap();
        let (_, mut saved) = plan_roots(&logger, &dest, &env, root.path(), &dirs, false)
            .await
            .unwrap();
        assert_eq!(saved[0].lock_file.as_deref(), Some(lock));
        let plan = show_plan(&dest, &dirs[0], &env).await.unwrap();
        assert_eq!(plan["terraform_version"], version);

        let (target, roots) = lay_out(state.path(), "approved");
        let mismatch = apply_roots(
            &logger,
            &dest,
            &RunEnv::default(),
            target.path(),
            &roots,
            &saved,
        )
        .await
        .unwrap_err();
        assert!(mismatch.to_string().contains("selection changed"));
        assert!(!roots[0].join(PLAN_FILE).exists());
        let approved_lock = saved[0].lock_file.take();
        let err = apply_roots(&logger, &dest, &env, target.path(), &roots, &saved)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("no provider lock"));
        assert_eq!(state_output(state.path()), None);

        saved[0].lock_file = approved_lock;
        apply_roots(&logger, &dest, &env, target.path(), &roots, &saved)
            .await
            .unwrap();
        assert_eq!(state_output(state.path()).as_deref(), Some("approved"));
        let reports = drift_roots(&logger, &dest, &env, target.path(), &roots)
            .await
            .unwrap();
        assert!(!reports[0].drifted);
        assert_eq!(
            std::fs::read_to_string(roots[0].join(LOCK_FILE)).unwrap(),
            lock
        );
    }

    #[test]
    fn the_lock_file_policy_defaults_to_warn_and_refuses_anything_unknown() {
        let policy = |v: &[(&str, &str)]| lock_file_policy(&destination_with(v));
        assert_eq!(policy(&[]).unwrap(), LockFilePolicy::Warn);
        assert_eq!(
            policy(&[("terraform_lock_file", "warn")]).unwrap(),
            LockFilePolicy::Warn
        );
        assert_eq!(
            policy(&[("terraform_lock_file", " require ")]).unwrap(),
            LockFilePolicy::Require
        );
        assert!(policy(&[("terraform_lock_file", "required")]).is_err());
    }

    fn root_with_lock(lock: Option<&str>) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("main.tf"),
            "resource \"terraform_data\" \"x\" {}\n",
        )
        .unwrap();
        if let Some(lock) = lock {
            std::fs::write(dir.path().join(LOCK_FILE), lock).unwrap();
        }
        dir
    }

    /// Locks a provider the root does not use, which `init` would remove.
    const STALE_LOCK: &str = r#"provider "registry.opentofu.org/hashicorp/random" {
  version = "3.9.1"
  hashes = [
    "zh:0000000000000000000000000000000000000000000000000000000000000000",
  ]
}
"#;

    const REQUIRE: &[(&str, &str)] = &[("terraform_lock_file", "require")];

    #[tokio::test]
    async fn require_refuses_a_root_without_a_lock_file_before_terraform_runs() {
        let root = root_with_lock(None);
        let error = init(
            &DestinationLogger::detached(),
            &destination_with(REQUIRE),
            root.path(),
            &RunEnv::default(),
        )
        .await
        .expect_err("no lock file");

        assert!(
            format!("{error:#}").contains("has no .terraform.lock.hcl"),
            "{error:#}"
        );
        assert!(!root.path().join(".terraform").exists(), "terraform ran");
    }

    #[tokio::test]
    async fn require_fails_init_when_the_lock_file_does_not_match() {
        let _exe = TERRAFORM_EXE_LOCK.lock().await;
        require_terraform();
        let root = root_with_lock(Some(STALE_LOCK));
        let error = init(
            &DestinationLogger::detached(),
            &destination_with(REQUIRE),
            root.path(),
            &RunEnv::default(),
        )
        .await
        .expect_err("a lock init would change");

        assert!(
            format!("{error:#}").contains("lists other providers"),
            "{error:#}"
        );
        assert_eq!(
            std::fs::read_to_string(root.path().join(LOCK_FILE)).unwrap(),
            STALE_LOCK,
            "the committed lock was changed"
        );
    }

    #[tokio::test]
    async fn require_accepts_a_lock_file_init_leaves_alone() {
        let _exe = TERRAFORM_EXE_LOCK.lock().await;
        require_terraform();
        let root = root_with_lock(Some("# no providers\n"));
        init(
            &DestinationLogger::detached(),
            &destination_with(REQUIRE),
            root.path(),
            &RunEnv::default(),
        )
        .await
        .expect("a matching lock initialises");
    }

    #[tokio::test]
    async fn saved_apply_refuses_to_change_or_drop_its_module_pins() {
        let _exe = TERRAFORM_EXE_LOCK.lock().await;
        require_terraform();
        let logger = DestinationLogger::detached();
        let destination = destination_with(&[(NORMAL_MODULE_MIRROR_KEY, "required")]);
        let state = tempfile::tempdir().unwrap();
        let (plan_root, plan_dirs) = lay_out(state.path(), "approved");
        let mut env = RunEnv {
            modules: Some("reviewed manifest".into()),
            ..Default::default()
        };
        let (_, saved) = plan_roots(
            &logger,
            &destination,
            &env,
            plan_root.path(),
            &plan_dirs,
            false,
        )
        .await
        .unwrap();

        for modules in [Some("other manifest"), None, Some("reviewed manifest")] {
            env.modules = modules.map(str::to_owned);
            let (root, dirs) = lay_out(state.path(), "not the approved plan");
            let result = apply_roots(&logger, &destination, &env, root.path(), &dirs, &saved).await;
            if modules == Some("reviewed manifest") {
                result.unwrap();
                assert_eq!(state_output(state.path()).as_deref(), Some("approved"));
            } else {
                assert!(
                    result
                        .unwrap_err()
                        .to_string()
                        .contains("module mirror selection or pins changed")
                );
                assert!(!dirs[0].join(".terraform").exists(), "init ran");
                assert_eq!(state_output(state.path()), None);
            }
        }
    }

    #[tokio::test]
    async fn the_deploy_stage_refuses_a_plan_lock_that_lists_other_providers() {
        let _exe = TERRAFORM_EXE_LOCK.lock().await;
        require_terraform();
        let logger = DestinationLogger::detached();
        let dest = destination_with(&[]);
        let state = tempfile::tempdir().unwrap();

        let (plan_root, plan_dirs) = lay_out(state.path(), "approved");
        let (_, mut saved) = plan_roots(
            &logger,
            &dest,
            &RunEnv::default(),
            plan_root.path(),
            &plan_dirs,
            false,
        )
        .await
        .expect("plan");
        saved[0].lock_file = Some(STALE_LOCK.to_string());

        let (apply_root, apply_dirs) = lay_out(state.path(), "approved");
        stage_saved_roots(
            &logger,
            &dest,
            &RunEnv::default(),
            apply_root.path(),
            &apply_dirs,
            &saved,
        )
        .await
        .expect_err("a lock the plan stage did not use");
        assert_eq!(state_output(state.path()), None, "nothing was applied");
    }

    #[tokio::test]
    async fn warn_lets_a_mismatched_or_missing_lock_file_through() {
        let _exe = TERRAFORM_EXE_LOCK.lock().await;
        require_terraform();
        for lock in [Some(STALE_LOCK), None] {
            let root = root_with_lock(lock);
            init(
                &DestinationLogger::detached(),
                &destination_with(&[]),
                root.path(),
                &RunEnv::default(),
            )
            .await
            .expect("warn never fails init over the lock file");
        }
    }

    #[test]
    fn parallelism_comes_from_the_destination_and_ignores_nonsense() {
        assert_eq!(
            parallelism(&destination_with(&[("tf_parallelism", "30")])),
            Some(30)
        );
        assert_eq!(
            parallelism(&destination_with(&[("tf_parallelism", " 5 ")])),
            Some(5)
        );
        assert_eq!(
            parallelism(&destination_with(&[("tf_parallelism", "0")])),
            None
        );
        assert_eq!(
            parallelism(&destination_with(&[("tf_parallelism", "lots")])),
            None
        );
        assert_eq!(parallelism(&destination_with(&[])), None);
    }

    #[tokio::test]
    async fn no_role_arn_writes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let dest = destination_with(&[("aws_region", "eu-west-1")]);

        assert!(write_aws_profile(dir.path(), &dest).await.is_none());
        assert!(
            !dir.path().join(".aws-config").exists(),
            "a destination without a role must be left entirely alone"
        );
    }

    #[tokio::test]
    async fn an_empty_role_arn_is_the_same_as_none() {
        let dir = tempfile::tempdir().unwrap();
        let dest = destination_with(&[("aws_role_arn", "")]);

        assert!(write_aws_profile(dir.path(), &dest).await.is_none());
    }

    #[tokio::test]
    async fn a_role_alone_assumes_from_the_task_role() {
        let dir = tempfile::tempdir().unwrap();
        let dest = destination_with(&[
            (
                "aws_role_arn",
                "arn:aws:iam::462774209206:role/ForestTerraformDeploy",
            ),
            ("aws_region", "eu-west-1"),
        ]);

        let path = write_aws_profile(dir.path(), &dest)
            .await
            .expect("a profile");
        let config = std::fs::read_to_string(&path).unwrap();

        assert!(config.contains("[profile forest]"));
        assert!(config.contains("role_arn = arn:aws:iam::462774209206:role/ForestTerraformDeploy"));
        assert!(
            config.contains("credential_source = EcsContainer"),
            "without static keys the base credentials must be the task role, got:\n{config}"
        );
        assert!(!config.contains("aws_secret_access_key"));
        assert!(config.contains("region = eu-west-1"));
    }

    #[tokio::test]
    async fn static_keys_become_a_source_profile_for_the_role() {
        let dir = tempfile::tempdir().unwrap();
        let dest = destination_with(&[
            (
                "aws_role_arn",
                "arn:aws:iam::618060699933:role/ForestTerraformDeploy",
            ),
            ("aws_access_key_id", "AKIAEXAMPLE"),
            ("aws_secret_access_key", "shhh"),
        ]);

        let path = write_aws_profile(dir.path(), &dest)
            .await
            .expect("a profile");
        let config = std::fs::read_to_string(&path).unwrap();

        assert!(config.contains("[profile forest-source]"));
        assert!(config.contains("source_profile = forest-source"));
        assert!(config.contains("aws_access_key_id = AKIAEXAMPLE"));
        assert!(!config.contains("credential_source"));
    }

    #[tokio::test]
    async fn the_session_name_is_bounded_and_sts_safe() {
        let dir = tempfile::tempdir().unwrap();
        let mut dest = destination_with(&[("aws_role_arn", "arn:aws:iam::1:role/r")]);
        dest.environment = format!("platform/prod {}", "x".repeat(120));

        let path = write_aws_profile(dir.path(), &dest)
            .await
            .expect("a profile");
        let config = std::fs::read_to_string(&path).unwrap();
        let line = config
            .lines()
            .find(|l| l.starts_with("role_session_name = "))
            .expect("a session name");
        let name = line.trim_start_matches("role_session_name = ");

        assert!(name.len() <= 64, "STS caps this at 64, got {}", name.len());
        assert!(
            name.chars()
                .all(|c| c.is_ascii_alphanumeric() || "+=,.@-_".contains(c)),
            "unexpected character in {name}"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn the_profile_is_not_world_readable() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let dest = destination_with(&[
            ("aws_role_arn", "arn:aws:iam::1:role/r"),
            ("aws_access_key_id", "AKIAEXAMPLE"),
            ("aws_secret_access_key", "shhh"),
        ]);

        let path = write_aws_profile(dir.path(), &dest)
            .await
            .expect("a profile");
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "the file can hold access keys");
    }

    #[test]
    fn resolve_terraform_exe_uses_env_override_when_set() {
        let _exe = TERRAFORM_EXE_LOCK.blocking_lock();
        let prev = std::env::var("TERRAFORM_EXE").ok();

        unsafe {
            std::env::set_var("TERRAFORM_EXE", "my-custom-tf");
        }
        assert_eq!(resolve_terraform_exe(), "my-custom-tf");

        unsafe {
            std::env::set_var("TERRAFORM_EXE", "");
        }
        assert!(!resolve_terraform_exe().is_empty());

        match prev {
            Some(v) => unsafe { std::env::set_var("TERRAFORM_EXE", v) },
            None => unsafe { std::env::remove_var("TERRAFORM_EXE") },
        }
    }

    fn destination(name: &str, environment: &str, type_name: &str) -> Destination {
        Destination::new(
            "understory",
            name,
            environment,
            HashMap::new(),
            forest_models::DestinationType {
                organisation: "forest".into(),
                name: type_name.into(),
                version: 1,
                description: String::new(),
                fields: vec![],
            },
        )
    }

    fn item_record(
        env: &str,
        selector: &str,
        destination_type: &str,
    ) -> (std::path::PathBuf, String) {
        (
            std::path::PathBuf::from(format!(
                "{env}/{selector}/{destination_type}/forest/config.json"
            )),
            serde_json::json!({
                "env": env,
                "destination": selector,
                "destination_type": destination_type,
                "config": {},
            })
            .to_string(),
        )
    }

    #[test]
    fn a_destination_state_id_is_one_url_segment_and_unique_per_name() {
        let a = TerraformStateStore::destination_state_id("dev", "p1", "dev/eu-west-1/core");
        let b = TerraformStateStore::destination_state_id("dev", "p1", "dev-eu-west-1-core");

        assert!(!a.contains('/'), "{a}");
        assert!(a.starts_with("dev.p1.dev-eu-west-1-core-"), "{a}");
        assert_ne!(a, b);
        assert_eq!(
            a,
            TerraformStateStore::destination_state_id("dev", "p1", "dev/eu-west-1/core")
        );
        assert_ne!(a, TerraformStateStore::legacy_state_id("dev", "p1"));
    }

    #[test]
    fn a_refresh_drops_only_what_read_as_missing() {
        let plan = serde_json::json!({
            "resource_drift": [
                {"address": "aws_iam_role.function", "change": {"actions": ["update"]}},
                {"address": "aws_iam_role_policy.function", "change": {"actions": ["delete"]}}
            ]
        });
        assert_eq!(
            dropped_by_refresh(&plan),
            vec!["aws_iam_role_policy.function"]
        );
        assert!(dropped_by_refresh(&serde_json::json!({})).is_empty());
    }

    #[test]
    fn one_destination_takes_exactly_one_terraform_root() {
        let dest = destination("dev/eu-west-1/core", "dev", "terraform");
        let root = std::path::PathBuf::from("/w/dev/a/forest/terraform@1");
        let other = std::path::PathBuf::from("/w/dev/b/forest/terraform@1");

        assert!(ensure_one_root(std::slice::from_ref(&root), &dest).is_ok());
        assert!(ensure_one_root(&[], &dest).is_err());

        let err = ensure_one_root(&[root, other], &dest)
            .unwrap_err()
            .to_string();
        assert!(err.contains("share one state"), "{err}");
    }

    #[tokio::test]
    async fn a_selector_containing_a_slash_still_resolves_to_its_directory() {
        let temp = std::path::Path::new("/tmp/forest-work-dirs-test");
        let files = vec![item_record(
            "platform-dev",
            "^dev/.*$",
            "forest/terraform@1",
        )];

        let dirs = work_dirs(
            temp,
            &destination(
                "dev/eu-west-1/infrastructure-platform",
                "platform-dev",
                "terraform",
            ),
            &files,
        )
        .await
        .expect("resolve");

        assert_eq!(
            dirs,
            vec![temp.join("platform-dev/^dev/.*$/forest/terraform@1")],
        );
    }

    #[tokio::test]
    async fn an_item_of_another_type_does_not_supply_a_directory() {
        let temp = std::path::Path::new("/tmp/forest-work-dirs-test");
        let files = vec![item_record("platform-dev", ".*", "forest/generic@1")];

        let dirs = work_dirs(
            temp,
            &destination(
                "dev/eu-west-1/infrastructure-platform",
                "platform-dev",
                "terraform",
            ),
            &files,
        )
        .await
        .expect("resolve");

        assert!(dirs.is_empty(), "got: {dirs:?}");
    }

    #[tokio::test]
    async fn the_right_item_of_several_supplies_the_directory() {
        let temp = std::path::Path::new("/tmp/forest-work-dirs-test");
        let files = vec![
            item_record("platform-dev", ".*", "forest/generic@1"),
            item_record("platform-dev", "^dev/.*$", "forest/terraform@1"),
        ];

        let dirs = work_dirs(
            temp,
            &destination(
                "dev/eu-west-1/infrastructure-platform",
                "platform-dev",
                "terraform",
            ),
            &files,
        )
        .await
        .expect("resolve");

        assert_eq!(
            dirs,
            vec![temp.join("platform-dev/^dev/.*$/forest/terraform@1")],
        );
    }

    #[tokio::test]
    async fn an_item_for_another_environment_is_ignored() {
        let temp = std::path::Path::new("/tmp/forest-work-dirs-test");
        let files = vec![item_record("platform-prod", ".*", "forest/terraform@1")];

        let dirs = work_dirs(
            temp,
            &destination("dev/eu-west-1/x", "platform-dev", "terraform"),
            &files,
        )
        .await
        .expect("resolve");

        assert!(dirs.is_empty(), "got: {dirs:?}");
    }

    pub(super) static TERRAFORM_EXE_LOCK: tokio::sync::Mutex<()> =
        tokio::sync::Mutex::const_new(());

    fn require_terraform() {
        let exe = resolve_terraform_exe();
        let found = std::process::Command::new(&exe)
            .arg("version")
            .output()
            .is_ok_and(|o| o.status.success());
        assert!(
            found,
            "these tests need `tofu` or `terraform` on PATH (CI installs OpenTofu 1.12.6)"
        );
    }

    async fn test_logger() -> DestinationLogger {
        let url = std::env::var("DATABASE_URL").expect("DATABASE_URL — see apps/forest/CLAUDE.md");
        let db = sqlx::PgPool::connect(&url).await.expect("connect");
        DestinationLogger::new(
            ReleaseItem {
                id: uuid::Uuid::now_v7(),
                release_intent_id: uuid::Uuid::now_v7(),
                artifact: uuid::Uuid::now_v7(),
                project_id: uuid::Uuid::now_v7(),
                destination_id: uuid::Uuid::now_v7(),
                status: "RUNNING".into(),
                project: "saved-plan-test".into(),
            },
            crate::services::release_logs_registry::ReleaseLogsRegistry::new(db),
        )
    }

    fn lay_out(
        state_dir: &std::path::Path,
        input: &str,
    ) -> (tempfile::TempDir, Vec<std::path::PathBuf>) {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("dev/^dev/x$/forest/terraform@1");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("main.tf"),
            format!(
                r#"
terraform {{
  backend "local" {{
    path = "{}/terraform.tfstate"
  }}
}}

resource "terraform_data" "x" {{
  input = "{input}"
}}

output "o" {{
  value = terraform_data.x.output
}}
"#,
                state_dir.display()
            ),
        )
        .unwrap();
        (root, vec![dir])
    }

    fn state_output(state_dir: &std::path::Path) -> Option<String> {
        let state = std::fs::read_to_string(state_dir.join("terraform.tfstate")).ok()?;
        let state: serde_json::Value = serde_json::from_str(&state).ok()?;
        state["outputs"]["o"]["value"].as_str().map(str::to_string)
    }

    #[tokio::test]
    async fn the_deploy_stage_applies_the_approved_plan_not_a_fresh_one() {
        let _exe = TERRAFORM_EXE_LOCK.lock().await;
        require_terraform();
        let logger = test_logger().await;
        let dest = destination_with(&[]);
        let state = tempfile::tempdir().unwrap();

        let (plan_root, plan_dirs) = lay_out(state.path(), "approved");
        let (outputs, saved) = plan_roots(
            &logger,
            &dest,
            &RunEnv::default(),
            plan_root.path(),
            &plan_dirs,
            false,
        )
        .await
        .expect("plan");
        assert!(outputs[0].1.contains("will be created"), "{}", outputs[0].1);
        assert_eq!(saved.len(), 1);
        assert!(!saved[0].plan.is_empty());
        assert!(saved[0].has_changes, "creating a resource is a change");

        let (apply_root, apply_dirs) = lay_out(state.path(), "changed");
        apply_roots(
            &logger,
            &dest,
            &RunEnv::default(),
            apply_root.path(),
            &apply_dirs,
            &saved,
        )
        .await
        .expect("apply the saved plan");

        assert_eq!(state_output(state.path()).as_deref(), Some("approved"));
    }

    #[tokio::test]
    async fn a_sensitive_value_in_the_plan_never_reaches_the_policy_plan() {
        let _exe = TERRAFORM_EXE_LOCK.lock().await;
        require_terraform();
        let logger = test_logger().await;
        let dest = destination_with(&[]);
        let state = tempfile::tempdir().unwrap();
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("dev/^dev/x$/forest/terraform@1");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("main.tf"),
            format!(
                r#"
terraform {{
  backend "local" {{
    path = "{}/terraform.tfstate"
  }}
}}

resource "terraform_data" "x" {{
  input = {{ password = sensitive("hunter2-policy-leak"), plain = "visible" }}
}}
"#,
                state.path().display()
            ),
        )
        .unwrap();
        let dirs = vec![dir];
        let (_, saved) = plan_roots(
            &logger,
            &dest,
            &RunEnv::default(),
            root.path(),
            &dirs,
            false,
        )
        .await
        .expect("plan");

        let plan = reduce_saved_roots(&dest, &RunEnv::default(), &dirs, &saved, None)
            .await
            .expect("reduce");

        let stored = serde_json::to_string(&plan).unwrap();
        assert!(!stored.contains("hunter2-policy-leak"), "{stored}");
        assert_eq!(plan.summary.create, 1);
        assert!(!plan.image_only);
    }

    fn server_env() -> Vec<(String, String)> {
        [
            ("PATH", "/usr/bin"),
            ("HTTPS_PROXY", "http://proxy"),
            ("AWS_REGION", "us-east-1"),
            ("AWS_ACCESS_KEY_ID", "server-key"),
            ("AWS_PROFILE", "server"),
            (
                "AWS_CONTAINER_CREDENTIALS_RELATIVE_URI",
                "/v2/credentials/x",
            ),
            ("TF_LOG", "info"),
            ("TF_VAR_injected", "x"),
            ("DATABASE_URL", "postgres://secret"),
            ("FOREST_SERVICE_ACCOUNT_API_KEY", "secret"),
            ("ACCESS_TOKEN_SECRET_KEY", "secret"),
            ("S3_SECRET_KEY", "secret"),
        ]
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .to_vec()
    }

    fn names(env: Vec<(String, String)>) -> Vec<String> {
        env.into_iter().map(|(k, _)| k).collect()
    }

    #[test]
    fn terraform_inherits_system_plumbing_and_nothing_else() {
        assert_eq!(
            names(inherited_env(server_env().into_iter())),
            ["PATH", "HTTPS_PROXY"]
        );
    }

    #[test]
    fn a_destination_without_aws_settings_gets_no_aws_identity() {
        let dest = destination_with(&[]);
        assert!(destination_aws_env(&dest, server_env().into_iter()).is_empty());
    }

    #[test]
    fn a_destination_assuming_a_role_with_the_task_role_gets_the_container_credentials() {
        let dest = destination_with(&[
            ("aws_role_arn", "arn:aws:iam::1:role/r"),
            ("aws_region", "eu-west-1"),
        ]);
        let env = destination_aws_env(&dest, server_env().into_iter());
        assert!(env.contains(&("AWS_REGION".into(), "eu-west-1".into())));
        assert_eq!(
            names(env),
            [
                "AWS_REGION",
                "AWS_DEFAULT_REGION",
                "AWS_CONTAINER_CREDENTIALS_RELATIVE_URI"
            ]
        );
    }

    #[test]
    fn a_destination_with_its_own_keys_does_not_get_the_task_role() {
        let dest = destination_with(&[
            ("aws_role_arn", "arn:aws:iam::1:role/r"),
            ("aws_access_key_id", "AKIAEXAMPLE"),
            ("aws_secret_access_key", "secret"),
        ]);
        assert!(destination_aws_env(&dest, server_env().into_iter()).is_empty());
    }

    #[test]
    fn running_as_the_server_identity_is_an_explicit_opt_in() {
        let dest = destination_with(&[("aws_credentials", "server"), ("aws_region", "eu-west-1")]);
        assert_eq!(
            names(destination_aws_env(&dest, server_env().into_iter())),
            [
                "AWS_REGION",
                "AWS_DEFAULT_REGION",
                "AWS_CONTAINER_CREDENTIALS_RELATIVE_URI"
            ]
        );
    }

    #[tokio::test]
    async fn a_projects_terraform_cannot_read_the_servers_database_url() {
        let _exe = TERRAFORM_EXE_LOCK.lock().await;
        require_terraform();
        assert!(
            std::env::var("DATABASE_URL").is_ok(),
            "the test environment sets DATABASE_URL"
        );
        let logger = test_logger().await;
        let dest = destination_with(&[]);
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("dev/^dev/x$/forest/terraform@1");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("main.tf"),
            r#"
resource "terraform_data" "probe" {
  provisioner "local-exec" {
    command = "env > seen.env"
  }
}
"#,
        )
        .unwrap();
        let dirs = vec![dir.clone()];

        let (_, saved) = plan_roots(
            &logger,
            &dest,
            &RunEnv::default(),
            root.path(),
            &dirs,
            false,
        )
        .await
        .expect("plan");
        apply_roots(
            &logger,
            &dest,
            &RunEnv::default(),
            root.path(),
            &dirs,
            &saved,
        )
        .await
        .expect("apply");

        let seen = std::fs::read_to_string(dir.join("seen.env")).unwrap();
        assert!(seen.lines().any(|l| l.starts_with("PATH=")));
        assert!(
            !seen.lines().any(|l| l.starts_with("DATABASE_URL=")),
            "{seen}"
        );
    }

    #[tokio::test]
    async fn staging_an_approved_plan_yields_its_changes_without_applying_them() {
        let _exe = TERRAFORM_EXE_LOCK.lock().await;
        require_terraform();
        let logger = test_logger().await;
        let dest = destination_with(&[]);
        let state = tempfile::tempdir().unwrap();

        let (plan_root, plan_dirs) = lay_out(state.path(), "approved");
        let (_, saved) = plan_roots(
            &logger,
            &dest,
            &RunEnv::default(),
            plan_root.path(),
            &plan_dirs,
            false,
        )
        .await
        .expect("plan");

        let (apply_root, apply_dirs) = lay_out(state.path(), "approved");
        let plans = stage_saved_roots(
            &logger,
            &dest,
            &RunEnv::default(),
            apply_root.path(),
            &apply_dirs,
            &saved,
        )
        .await
        .expect("stage");

        let evidence = change_evidence::classify(&plans);
        assert_eq!(evidence.resources.len(), 1);
        assert_eq!(evidence.resources[0].address, "terraform_data.x");
        assert_eq!(evidence.resources[0].actions, vec!["create"]);
        assert_eq!(
            evidence.kind,
            change_evidence::ChangeKind::Infrastructure,
            "terraform_data is not a workload"
        );
        assert_eq!(state_output(state.path()), None, "staging applies nothing");
    }

    #[tokio::test]
    async fn a_plan_against_state_that_already_matches_is_saved_as_changing_nothing() {
        let _exe = TERRAFORM_EXE_LOCK.lock().await;
        require_terraform();
        let logger = test_logger().await;
        let dest = destination_with(&[]);
        let state = tempfile::tempdir().unwrap();

        let (first_root, first_dirs) = lay_out(state.path(), "same");
        let (_, first) = plan_roots(
            &logger,
            &dest,
            &RunEnv::default(),
            first_root.path(),
            &first_dirs,
            false,
        )
        .await
        .expect("plan");
        apply_roots(
            &logger,
            &dest,
            &RunEnv::default(),
            first_root.path(),
            &first_dirs,
            &first,
        )
        .await
        .expect("apply");

        let (again_root, again_dirs) = lay_out(state.path(), "same");
        let (outputs, again) = plan_roots(
            &logger,
            &dest,
            &RunEnv::default(),
            again_root.path(),
            &again_dirs,
            false,
        )
        .await
        .expect("plan again");

        assert!(outputs[0].1.contains("No changes"), "{}", outputs[0].1);
        assert!(!again[0].has_changes);
        let json = show_plan(&dest, &again_dirs[0], &RunEnv::default())
            .await
            .unwrap();
        let report = PreviewReport::from_plan(&json, &[1; 32], &outputs[0].1).unwrap();
        assert!(
            report
                .totals
                .contains("0 to add, 0 to change, 0 to destroy")
        );
        assert!(report.resources.is_empty());
    }

    #[tokio::test]
    async fn a_stale_plan_fails_the_apply_instead_of_re_planning() {
        let _exe = TERRAFORM_EXE_LOCK.lock().await;
        require_terraform();
        let logger = test_logger().await;
        let dest = destination_with(&[]);
        let state = tempfile::tempdir().unwrap();

        let (plan_root, plan_dirs) = lay_out(state.path(), "approved");
        let (_, saved) = plan_roots(
            &logger,
            &dest,
            &RunEnv::default(),
            plan_root.path(),
            &plan_dirs,
            false,
        )
        .await
        .expect("plan");

        let (other_root, other_dirs) = lay_out(state.path(), "someone-else");
        run_command(
            &logger,
            &dest,
            &other_dirs[0],
            &RunEnv::default(),
            &["init", "-input=false"],
        )
        .await
        .unwrap();
        run_command(
            &logger,
            &dest,
            &other_dirs[0],
            &RunEnv::default(),
            &["apply", "-input=false", "-auto-approve"],
        )
        .await
        .unwrap();
        drop(other_root);

        let (apply_root, apply_dirs) = lay_out(state.path(), "approved");
        let error = apply_roots(
            &logger,
            &dest,
            &RunEnv::default(),
            apply_root.path(),
            &apply_dirs,
            &saved,
        )
        .await
        .expect_err("a stale plan must not apply");

        assert!(format!("{error:#}").contains("stale"), "{error:#}");
        assert_eq!(
            state_output(state.path()).as_deref(),
            Some("someone-else"),
            "nothing was applied over the other change"
        );
    }

    #[tokio::test]
    async fn a_destroy_plan_removes_what_it_showed_and_nothing_re_plans_it() {
        let _exe = TERRAFORM_EXE_LOCK.lock().await;
        require_terraform();
        let logger = test_logger().await;
        let dest = destination_with(&[]);
        let state = tempfile::tempdir().unwrap();

        let (live_root, live_dirs) = lay_out(state.path(), "live");
        let (_, saved) = plan_roots(
            &logger,
            &dest,
            &RunEnv::default(),
            live_root.path(),
            &live_dirs,
            false,
        )
        .await
        .unwrap();
        apply_roots(
            &logger,
            &dest,
            &RunEnv::default(),
            live_root.path(),
            &live_dirs,
            &saved,
        )
        .await
        .unwrap();
        assert_eq!(state_output(state.path()).as_deref(), Some("live"));

        let (plan_root, plan_dirs) = lay_out(state.path(), "live");
        let (outputs, saved) = plan_roots(
            &logger,
            &dest,
            &RunEnv::default(),
            plan_root.path(),
            &plan_dirs,
            true,
        )
        .await
        .unwrap();
        assert!(
            outputs[0].1.contains("will be destroyed"),
            "{}",
            outputs[0].1
        );

        let (apply_root, apply_dirs) = lay_out(state.path(), "live");
        apply_roots(
            &logger,
            &dest,
            &RunEnv::default(),
            apply_root.path(),
            &apply_dirs,
            &saved,
        )
        .await
        .unwrap();

        let state: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(state.path().join("terraform.tfstate")).unwrap(),
        )
        .unwrap();
        assert_eq!(
            state["resources"].as_array().map(|r| r.len()),
            Some(0),
            "everything the plan showed is gone: {state}"
        );
    }

    #[tokio::test]
    async fn drift_is_reported_when_the_world_moves_and_not_before() {
        let _exe = TERRAFORM_EXE_LOCK.lock().await;
        require_terraform();
        let logger = test_logger().await;
        let dest = destination_with(&[]);
        let state = tempfile::tempdir().unwrap();
        let managed = tempfile::tempdir().unwrap();
        let file = managed.path().join("managed.txt");

        let lay_out_file = || {
            let root = tempfile::tempdir().unwrap();
            let dir = root.path().join("dev/^dev/x$/forest/terraform@1");
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(
                dir.join("main.tf"),
                format!(
                    r#"
terraform {{
  backend "local" {{
    path = "{}/terraform.tfstate"
  }}
}}

resource "local_file" "x" {{
  filename = "{}"
  content  = "managed by forest"
}}
"#,
                    state.path().display(),
                    file.display()
                ),
            )
            .unwrap();
            (root, vec![dir])
        };

        let (root, dirs) = lay_out_file();
        let (_, saved) = plan_roots(
            &logger,
            &dest,
            &RunEnv::default(),
            root.path(),
            &dirs,
            false,
        )
        .await
        .unwrap();
        apply_roots(
            &logger,
            &dest,
            &RunEnv::default(),
            root.path(),
            &dirs,
            &saved,
        )
        .await
        .unwrap();
        assert!(file.exists());

        let (root, dirs) = lay_out_file();
        let reports = drift_roots(&logger, &dest, &RunEnv::default(), root.path(), &dirs)
            .await
            .unwrap();
        assert!(
            !reports[0].drifted,
            "just applied, nothing moved: {}",
            reports[0].output
        );

        std::fs::remove_file(&file).unwrap();

        let (root, dirs) = lay_out_file();
        let reports = drift_roots(&logger, &dest, &RunEnv::default(), root.path(), &dirs)
            .await
            .unwrap();
        assert!(reports[0].drifted, "{}", reports[0].output);
        assert!(
            reports[0].output.contains("local_file.x"),
            "{}",
            reports[0].output
        );

        let state_json: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(state.path().join("terraform.tfstate")).unwrap(),
        )
        .unwrap();
        assert_eq!(state_json["resources"].as_array().map(|r| r.len()), Some(1));
        assert!(!file.exists());
    }

    fn lay_out_config(main_tf: &str) -> (tempfile::TempDir, Vec<std::path::PathBuf>) {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("dev/^dev/x$/forest/terraform@1");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("main.tf"), main_tf).unwrap();
        (root, vec![dir])
    }

    #[tokio::test]
    async fn a_plan_names_a_changed_output_without_its_value() {
        let _exe = TERRAFORM_EXE_LOCK.lock().await;
        require_terraform();
        let state = tempfile::tempdir().unwrap();
        let (root, dirs) = lay_out_config(&format!(
            r#"
terraform {{
  backend "local" {{
    path = "{}/terraform.tfstate"
  }}
}}

output "service_user" {{
  value = {{
    access_key = "plain-output-credential"
  }}
}}
"#,
            state.path().display()
        ));
        let (outputs, _) = plan_roots(
            &DestinationLogger::detached(),
            &destination_with(&[]),
            &RunEnv::default(),
            root.path(),
            &dirs,
            false,
        )
        .await
        .expect("plan");
        let plan = &outputs[0].1;
        assert!(
            plan.contains("Changes to Outputs:\n  + service_user = (value hidden)"),
            "{plan}"
        );
        assert!(!plan.contains("plain-output-credential"), "{plan}");
    }

    #[tokio::test]
    async fn a_resource_that_reads_as_missing_after_the_apply_stays_in_state() {
        let _exe = TERRAFORM_EXE_LOCK.lock().await;
        require_terraform();
        let logger = test_logger().await;
        let dest = destination_with(&[]);
        let state = tempfile::tempdir().unwrap();
        let managed = tempfile::tempdir().unwrap();
        let file = managed.path().join("owned.txt");
        let config = format!(
            r#"
terraform {{
  backend "local" {{
    path = "{state}/terraform.tfstate"
  }}
}}

resource "local_file" "owned" {{
  filename = "{file}"
  content  = "forest"
}}

resource "terraform_data" "mover" {{
  depends_on = [local_file.owned]
  provisioner "local-exec" {{
    command = "printf moved > {file}"
  }}
}}
"#,
            state = state.path().display(),
            file = file.display()
        );

        let (root, dirs) = lay_out_config(&config);
        let (_, saved) = plan_roots(
            &logger,
            &dest,
            &RunEnv::default(),
            root.path(),
            &dirs,
            false,
        )
        .await
        .unwrap();
        apply_roots(
            &logger,
            &dest,
            &RunEnv::default(),
            root.path(),
            &dirs,
            &saved,
        )
        .await
        .unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "moved");

        let (root, dirs) = lay_out_config(&config);
        let reports = drift_roots(&logger, &dest, &RunEnv::default(), root.path(), &dirs)
            .await
            .unwrap();
        assert!(
            reports[0].drifted && reports[0].output.contains("local_file.owned"),
            "the refresh did not drop local_file.owned, so the check still sees it: {}",
            reports[0].output
        );
    }

    #[tokio::test]
    async fn a_refresh_that_fails_after_a_successful_apply_does_not_fail_the_release() {
        let _exe = TERRAFORM_EXE_LOCK.lock().await;
        require_terraform();
        let logger = test_logger().await;
        let dest = destination_with(&[]);
        let state = tempfile::tempdir().unwrap();
        let managed = tempfile::tempdir().unwrap();
        let file = managed.path().join("applied.txt");
        let config = format!(
            r#"
terraform {{
  backend "local" {{
    path = "{state}/terraform.tfstate"
  }}
}}

resource "local_file" "applied" {{
  filename = "{file}"
  content  = "forest"
}}

resource "terraform_data" "break_providers" {{
  depends_on = [local_file.applied]
  provisioner "local-exec" {{
    command = "rm -rf .terraform"
  }}
}}
"#,
            state = state.path().display(),
            file = file.display()
        );

        let (root, dirs) = lay_out_config(&config);
        let (_, saved) = plan_roots(
            &logger,
            &dest,
            &RunEnv::default(),
            root.path(),
            &dirs,
            false,
        )
        .await
        .unwrap();
        apply_roots(
            &logger,
            &dest,
            &RunEnv::default(),
            root.path(),
            &dirs,
            &saved,
        )
        .await
        .expect("the apply succeeded, so a failed refresh after it only warns");
        assert!(!dirs[0].join(".terraform").exists());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "forest");
    }

    /// The crowdin-sync case: changing an IAM role's inline policy leaves the
    /// role's `inline_policy` stale in state. Run with LocalStack:
    /// `FOREST_TEST_LOCALSTACK=http://127.0.0.1:4566 cargo test -- --ignored iam_policy`.
    #[tokio::test]
    #[ignore = "needs LocalStack IAM at FOREST_TEST_LOCALSTACK"]
    async fn an_iam_policy_change_followed_by_a_drift_check_reports_no_drift() {
        let _exe = TERRAFORM_EXE_LOCK.lock().await;
        require_terraform();
        let endpoint = std::env::var("FOREST_TEST_LOCALSTACK").expect("FOREST_TEST_LOCALSTACK");
        let logger = test_logger().await;
        let dest = destination_with(&[]);
        let state = tempfile::tempdir().unwrap();
        let role = format!("forest-drift-{}", uuid::Uuid::new_v4().simple());
        let config = |action: &str| {
            format!(
                r#"
terraform {{
  backend "local" {{
    path = "{state}/terraform.tfstate"
  }}
  required_providers {{
    aws = {{
      source  = "hashicorp/aws"
      version = "~> 6.40"
    }}
  }}
}}

provider "aws" {{
  region                      = "eu-west-1"
  access_key                  = "test"
  secret_key                  = "test"
  skip_credentials_validation = true
  skip_requesting_account_id  = true
  skip_metadata_api_check     = true
  endpoints {{
    iam = "{endpoint}"
    sts = "{endpoint}"
  }}
}}

resource "aws_iam_role" "function" {{
  name = "{role}"
  assume_role_policy = jsonencode({{
    Version   = "2012-10-17"
    Statement = [{{ Effect = "Allow", Action = "sts:AssumeRole", Principal = {{ Service = "lambda.amazonaws.com" }} }}]
  }})
}}

resource "aws_iam_role_policy" "function" {{
  name = "function"
  role = aws_iam_role.function.id
  policy = jsonencode({{
    Version   = "2012-10-17"
    Statement = [{{ Effect = "Allow", Action = "{action}", Resource = "*" }}]
  }})
}}
"#,
                state = state.path().display(),
            )
        };

        for action in ["logs:PutLogEvents", "logs:CreateLogStream"] {
            let (root, dirs) = lay_out_config(&config(action));
            let (_, saved) = plan_roots(
                &logger,
                &dest,
                &RunEnv::default(),
                root.path(),
                &dirs,
                false,
            )
            .await
            .unwrap();
            apply_roots(
                &logger,
                &dest,
                &RunEnv::default(),
                root.path(),
                &dirs,
                &saved,
            )
            .await
            .unwrap();

            let (root, dirs) = lay_out_config(&config(action));
            let reports = drift_roots(&logger, &dest, &RunEnv::default(), root.path(), &dirs)
                .await
                .unwrap();
            assert!(
                !reports[0].drifted,
                "after applying {action}: {}",
                reports[0].output
            );
        }
    }

    #[tokio::test]
    async fn a_root_with_no_saved_plan_is_refused_before_anything_runs() {
        let logger = test_logger().await;
        let dest = destination_with(&[]);
        let state = tempfile::tempdir().unwrap();
        let (root, dirs) = lay_out(state.path(), "x");

        let error = apply_roots(&logger, &dest, &RunEnv::default(), root.path(), &dirs, &[])
            .await
            .expect_err("no plan, no apply");

        assert!(format!("{error:#}").contains("saved no plan"), "{error:#}");
        assert!(state_output(state.path()).is_none(), "nothing ran");
    }

    #[test]
    fn every_roots_plan_is_shown_labelled_when_there_are_several() {
        assert_eq!(
            join_plan_outputs(vec![("a".into(), "plan a".into())]),
            "plan a"
        );

        let joined = join_plan_outputs(vec![
            ("a".into(), "plan a".into()),
            ("b".into(), "plan b".into()),
        ]);
        assert!(joined.contains("── a ──\nplan a"), "{joined}");
        assert!(joined.contains("── b ──\nplan b"), "{joined}");
    }

    #[test]
    fn a_work_dir_is_keyed_relative_to_its_release_root() {
        let root = std::path::Path::new("/tmp/abc");
        assert_eq!(
            root_key(root, &root.join("dev/^dev/.*$/forest/terraform@1")),
            "dev/^dev/.*$/forest/terraform@1"
        );
    }

    #[test]
    fn the_saved_plan_digest_does_not_depend_on_the_order_plans_are_listed_in() {
        let plan = |dir: &str| SavedPlan {
            work_dir: dir.into(),
            plan: dir.as_bytes().to_vec(),
            lock_file: None,
            has_changes: true,
        };
        assert_eq!(
            saved_plans_digest(&[plan("a"), plan("b")]),
            saved_plans_digest(&[plan("b"), plan("a")])
        );
        assert_ne!(
            saved_plans_digest(&[plan("a")]),
            saved_plans_digest(&[plan("a"), plan("b")])
        );
    }
}
