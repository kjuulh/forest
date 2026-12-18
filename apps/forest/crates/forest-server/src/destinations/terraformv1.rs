use std::{net::SocketAddr, os::fd::AsRawFd, process::Stdio, time::Instant};

use anyhow::Context;
use axum::{
    Json,
    body::Bytes,
    extract::{FromRequest, Path, Query, Request, State as AState},
    routing::post,
};
use axum::{response::IntoResponse, routing::get};
use forest_domain::pr_preview::PullRequestPreview;
use forest_domain::terraform_state::{Operation, Scope};
use forest_features::queries::get_stored_artifact::StoredArtifactFiles;
use forest_features::sagas::pr_preview_plan::PreviewReport;
use forest_infrastructure::ports::terraform::{
    CATALOG, NORMAL_MODULE_CATALOG, NORMAL_MODULE_MIRROR_KEY, OpenTofu, PROFILE_KEY,
    approved_plan_with_modules, read_plan_with_modules, stage_normal_modules,
};
use forest_infrastructure::runtime::temp_dir::{GuardedTempDirectory, TempDirectories};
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

use crate::secret_refs::Masks;
use crate::services::release_logs_registry::LogChannel;

mod proposed {
    use std::path::Path;

    use forest_infrastructure::ports::terraform::use_disposable_backend;
    use forest_persistence::repositories::pr_preview;
    use sqlx::PgConnection;
    use uuid::Uuid;

    use super::*;

    const STATE_FILE: &str = "terraform.tfstate";
    const MAX_PLAN_JSON_BYTES: u64 = 64 * 1024 * 1024;
    const MAX_ERROR_LINES: usize = 64;
    const MAX_ERROR_LINE_BYTES: u64 = 256 * 1024;
    const ERROR_LINE: &[u8] = br#"{"@level":"error""#;

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Output {
        Errors,
        Document,
    }

    #[derive(Debug)]
    struct StepFailure {
        step: &'static str,
        errors: Vec<String>,
    }

    impl std::fmt::Display for StepFailure {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "proposed Terraform {} failed", self.step)?;
            if !self.errors.is_empty() {
                write!(f, "; OpenTofu's errors are in the destination log")?;
            }
            Ok(())
        }
    }

    impl std::error::Error for StepFailure {}

    pub(super) fn enabled(destination: &Destination) -> bool {
        destination.metadata.contains_key("forest_github_source")
    }

    impl TerraformV1Destination {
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
            if let Ok((planned, _, _)) = &result
                && let Ok(mut conn) = self.tf_state.db.acquire().await
                && let Ok((current, _)) = snapshot(&mut conn, release, destination, false).await
                && current != *planned
            {
                let version = |v: Option<i64>| v.map_or("none".to_string(), |v| v.to_string());
                logger.log_stdout(&format!(
                    "Terraform state moved from version {} to {} during this preview; \
                     the plan shows changes against version {}",
                    version(*planned),
                    version(current),
                    version(*planned),
                ));
            }
            let result = result.map(|(_, summary, display)| (summary, display));
            let mut tx = self.tf_state.db.begin().await?;
            job.check_leased(&mut tx).await?;
            match result {
                Ok((summary, display)) => {
                    pr_preview::record_preview_ready(
                        &mut *tx,
                        annotation,
                        &destination.environment,
                        &destination.name,
                        &summary.summary_json,
                        &summary.diff_json,
                    )
                    .await?;
                    tx.commit().await?;
                    self.emit_preview_event(release, destination, annotation, preview, "ready")
                        .await;
                    Ok(format!(
                        "{NATIVE_PLAN_PREFIX}{}\n\n{display}",
                        summary.totals
                    ))
                }
                Err(failure) => {
                    let written = pr_preview::record_preview_failure_if_pending(
                        &mut *tx,
                        annotation,
                        &destination.environment,
                        &destination.name,
                        failure.code,
                    )
                    .await?;
                    tx.commit().await?;
                    if written {
                        self.emit_preview_event(
                            release,
                            destination,
                            annotation,
                            preview,
                            failure.code,
                        )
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
        ) -> Result<(Option<i64>, PreviewReport, String), PreviewPlanFailure> {
            let started = Instant::now();
            let staged = self
                .stage_source(release, destination, !enabled(destination))
                .await
                .map_err(|_| {
                    failure("unavailable", "could not stage the proposed Terraform root")
                })?;
            log_plan_timing(logger, "stage source", started);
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
                if version.is_some() && state.is_none() {
                    return Err(failure(
                        "unavailable",
                        "Terraform state exceeds the proposed plan size limit",
                    ));
                }
                let dir = &staged.dirs[0];
                use_disposable_backend(dir).await.map_err(|_| {
                    failure(
                        "unavailable",
                        "could not isolate the proposed Terraform backend",
                    )
                })?;
                stage_snapshot(dir, state.as_deref()).await.map_err(|_| {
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
                            return PreviewPlanFailure::new("unavailable", error);
                        }
                        match error.downcast::<StepFailure>() {
                            Ok(step) => {
                                for error in &step.errors {
                                    logger.log_stderr(error);
                                }
                                PreviewPlanFailure::new("execution_failed", step)
                            }
                            Err(_) => failure("execution_failed", "proposed Terraform plan failed"),
                        }
                    })?;
                let summary = self.preview_report(destination, &plan, &display)?;
                Ok((version, summary, display))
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

    /// Use the ordinary read-only locator, including state restored before a
    /// binding exists. A proposed plan never claims or creates a binding.
    async fn snapshot(
        conn: &mut PgConnection,
        release: &ReleaseItem,
        destination: &Destination,
        content: bool,
    ) -> anyhow::Result<(Option<i64>, Option<String>)> {
        let project = release.project_id.to_string();
        let state_id = TerraformStateStore::lookup_state_id_on(
            conn,
            &destination.organisation,
            &destination.environment,
            &project,
            Some(&destination.name),
        )
        .await
        .map_err(|error| anyhow::anyhow!("{error:?}"))?;
        forest_persistence::repositories::pr_preview::state_head(
            conn,
            release.destination_id,
            &destination.organisation,
            &destination.name,
            &destination.environment,
            &project,
            &state_id,
            &TerraformStateStore::legacy_state_id(&destination.environment, &project),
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

    async fn stage_snapshot(dir: &Path, state: Option<&str>) -> anyhow::Result<()> {
        if let Some(state) = state {
            write_snapshot(dir, state.as_bytes()).await?;
        } else {
            anyhow::ensure!(
                !tokio::fs::try_exists(dir.join(STATE_FILE)).await?,
                "the proposed root already contains local state"
            );
        }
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
        let readonly = tokio::fs::try_exists(dir.join(LOCK_FILE)).await?;
        if !readonly {
            anyhow::ensure!(
                !enabled(destination)
                    && env.engine.is_none()
                    && lock_file_policy(destination)? != LockFilePolicy::Require,
                "missing provider lock"
            );
            logger.log_stderr("forest: warning: this Terraform root has no provider lock file");
        }
        let args = ["init", "-input=false", "-json", "-lockfile=readonly"];
        let args = if readonly { &args[..] } else { &args[..3] };
        let (code, errors) =
            proposed_command(logger, destination, dir, env, args, Output::Errors).await?;
        step_succeeded(logger, "init", code == 0, &errors)?;
        let started = Instant::now();
        let (code, display) = run_logged(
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
            Capture::Stdout,
            true,
        )
        .await?;
        log_plan_timing(logger, "plan", started);
        anyhow::ensure!(
            matches!(code, 0 | 2),
            "proposed Terraform plan failed; see the destination log"
        );
        let (code, output) = proposed_command(
            logger,
            destination,
            dir,
            env,
            &["show", "-json", PLAN_FILE],
            Output::Document,
        )
        .await?;
        anyhow::ensure!(code == 0, "proposed Terraform show failed");
        let plan = serde_json::from_slice(&output).context("invalid proposed plan document")?;
        Ok((plan, display))
    }

    fn step_succeeded(
        logger: &DestinationLogger,
        step: &'static str,
        succeeded: bool,
        errors: &[u8],
    ) -> anyhow::Result<()> {
        if succeeded {
            return Ok(());
        }
        Err(StepFailure {
            step,
            errors: forest_domain::terraform_diagnostics::errors(errors, |text| logger.mask(text)),
        }
        .into())
    }

    async fn error_lines(output: impl AsyncRead + Unpin) -> std::io::Result<Vec<u8>> {
        let mut output = BufReader::new(output);
        let mut kept = Vec::new();
        let mut count = 0;
        let mut line = Vec::new();
        let mut overlong = false;
        loop {
            line.clear();
            let read = (&mut output)
                .take(MAX_ERROR_LINE_BYTES)
                .read_until(b'\n', &mut line)
                .await?;
            if read == 0 {
                return Ok(kept);
            }
            let complete = line.ends_with(b"\n");
            if complete && !overlong && count < MAX_ERROR_LINES && line.starts_with(ERROR_LINE) {
                kept.extend_from_slice(&line);
                count += 1;
            }
            overlong = !complete;
        }
    }

    async fn proposed_command(
        logger: &DestinationLogger,
        destination: &Destination,
        dir: &Path,
        env: &RunEnv,
        args: &[&str],
        capture: Output,
    ) -> anyhow::Result<(i32, Vec<u8>)> {
        let started = Instant::now();
        crate::release_drain::ensure_not_interrupted()?;
        let (mut command, _inputs) =
            logged_command(logger, destination, dir, env, args, true).await?;
        let mut child = command
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .process_group(0)
            .spawn()?;
        let mut group = ProcessGroupGuard {
            pgid: child.id().and_then(|id| i32::try_from(id).ok()),
        };
        let output = child.stdout.take();
        let (status, data) = tokio::try_join!(group.wait_and_close_pipes(&mut child), async {
            let mut data = Vec::new();
            match (output, capture) {
                (Some(output), Output::Errors) => data = error_lines(output).await?,
                (Some(output), Output::Document) => {
                    output
                        .take(MAX_PLAN_JSON_BYTES + 1)
                        .read_to_end(&mut data)
                        .await?;
                    anyhow::ensure!(
                        data.len() as u64 <= MAX_PLAN_JSON_BYTES,
                        "proposed plan JSON exceeds limit"
                    );
                }
                (None, _) => {}
            }
            Ok(data)
        },)?;
        log_plan_timing(logger, args[0], started);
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
            assert!(display.contains("Changes to Outputs:"));
            assert!(display.contains(r#"changed = "before" -> "after""#));
            assert_eq!(plan["output_changes"]["changed"]["before"], "before");
            assert_eq!(plan["output_changes"]["changed"]["after"], "after");
            assert_eq!(tokio::fs::read(dir.join(STATE_FILE)).await?, before);
            assert_eq!(tokio::fs::read_to_string(dir.join(LOCK_FILE)).await?, lock);
            assert!(write_snapshot(dir, b"cannot overwrite").await.is_err());
            Ok(())
        }

        #[tokio::test]
        async fn an_unseeded_component_preview_without_a_lock_plans_without_creating_state()
        -> anyhow::Result<()> {
            let _exe = TERRAFORM_EXE_LOCK.lock().await;
            let temp = tempfile::tempdir()?;
            let dir = temp.path();
            tokio::fs::write(
                dir.join("main.tf"),
                r#"resource "terraform_data" "first" { input = "new root" }"#,
            )
            .await?;
            let mut env = RunEnv::default();
            private_scratch(dir, &mut env).await?;
            use_disposable_backend(dir).await?;
            stage_snapshot(dir, None).await?;
            let (plan, _) = plan_on_snapshot(
                &DestinationLogger::detached(),
                &destination_with(&[]),
                dir,
                &env,
            )
            .await?;
            assert_eq!(
                plan["resource_changes"][0]["address"],
                "terraform_data.first"
            );
            assert_eq!(
                plan["resource_changes"][0]["change"]["actions"],
                serde_json::json!(["create"])
            );
            assert!(!dir.join(STATE_FILE).exists());
            Ok(())
        }

        #[tokio::test]
        async fn a_failed_proposed_plan_keeps_diagnostics_in_the_log() -> anyhow::Result<()> {
            let _exe = TERRAFORM_EXE_LOCK.lock().await;
            let temp = tempfile::tempdir()?;
            let dir = temp.path();
            tokio::fs::write(
                dir.join("main.tf"),
                r#"
    locals { hidden = "snippet-only-value" }
    output "policy" { value = file("${path.module}/data/${local.hidden == "" ? "a" : "policy"}.json") }
    "#,
            )
            .await?;
            tokio::fs::write(dir.join(LOCK_FILE), "# no external providers\n").await?;
            let mut env = RunEnv::default();
            private_scratch(dir, &mut env).await?;
            use_disposable_backend(dir).await?;
            write_snapshot(dir, br#"{"version":4,"terraform_version":"1.13.11","serial":1,"lineage":"4a379b09-3b16-4291-b89f-8779b3c079d2","outputs":{},"resources":[]}"#).await?;
            let failure = plan_on_snapshot(
                &DestinationLogger::detached(),
                &destination_with(&[]),
                dir,
                &env,
            )
            .await
            .unwrap_err();
            assert!(failure.to_string().contains("see the destination log"));
            assert!(!failure.to_string().contains("data/policy.json"));
            Ok(())
        }

        #[tokio::test]
        async fn only_bounded_error_records_are_kept_from_opentofus_log() -> anyhow::Result<()> {
            let error = br#"{"@level":"error","@message":"kept"}"#;
            let mut log = Vec::new();
            log.extend_from_slice(b"{\"@level\":\"info\",\"@message\":\"dropped\"}\n");
            log.extend_from_slice(ERROR_LINE);
            log.resize(log.len() + 2 * MAX_ERROR_LINE_BYTES as usize, b'x');
            log.push(b'\n');
            for _ in 0..MAX_ERROR_LINES + 5 {
                log.extend_from_slice(error);
                log.push(b'\n');
            }
            let kept = error_lines(log.as_slice()).await?;
            assert_eq!(kept.split(|b| *b == b'\n').count() - 1, MAX_ERROR_LINES);
            assert!(kept.starts_with(error));
            Ok(())
        }

        #[sqlx::test(migrations = "./migrations")]
        async fn proposed_snapshot_uses_the_ordinary_read_only_state_locator(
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
            let empty = snapshot(&mut conn, &release, &destination, true).await?;
            assert_eq!(empty, (None, None));
            assert_eq!(
                snapshot(&mut conn, &release, &destination, false).await?,
                empty
            );
            sqlx::query("INSERT INTO terraform_states(id,state_id,content) VALUES (10,$1,'{}'), (11,$1,'{\"serial\":11}')")
                .bind(&locator).execute(&mut *conn).await?;
            assert_eq!(
                snapshot(&mut conn, &release, &destination, true).await?,
                (Some(11), Some("{\"serial\":11}".into()))
            );
            assert!(
                !sqlx::query_scalar::<_, bool>(
                    "SELECT EXISTS(SELECT 1 FROM terraform_state_bindings WHERE state_id=$1)"
                )
                .bind(&locator)
                .fetch_one(&mut *conn)
                .await?
            );
            sqlx::query("INSERT INTO terraform_state_bindings(state_id,organisation,destination) VALUES($1,'fixture',$2)")
                .bind(&locator).bind(&destination.name)
                .execute(&mut *conn).await?;
            assert_eq!(
                snapshot(&mut conn, &release, &destination, true).await?,
                (Some(11), Some("{\"serial\":11}".into()))
            );
            assert_eq!(
                snapshot(&mut conn, &release, &destination, false).await?,
                (Some(11), None)
            );
            sqlx::query(
                "UPDATE terraform_state_bindings SET destination='legacy-owner' WHERE state_id=$1",
            )
            .bind(&locator)
            .execute(&mut *conn)
            .await?;
            assert!(
                pr_preview::state_head(
                    &mut conn,
                    release.destination_id,
                    &destination.organisation,
                    &destination.name,
                    &destination.environment,
                    &release.project_id.to_string(),
                    &locator,
                    &locator,
                    true,
                )
                .await
                .is_err(),
                "a legacy locator selected before the claim cannot read the new owner's head"
            );
            let scoped = TerraformStateStore::destination_state_id(
                &destination.environment,
                &release.project_id.to_string(),
                &destination.name,
            );
            sqlx::query("INSERT INTO terraform_states(id,state_id,content) VALUES (12,$1,'{\"serial\":12}')")
                .bind(&scoped)
                .execute(&mut *conn)
                .await?;
            assert_eq!(
                snapshot(&mut conn, &release, &destination, true).await?,
                (Some(12), Some("{\"serial\":12}".into()))
            );
            sqlx::query("UPDATE destinations SET metadata = '{}' WHERE id = $1")
                .bind(release.destination_id)
                .execute(&mut *conn)
                .await?;
            destination.metadata.clear();
            assert_eq!(
                snapshot(&mut conn, &release, &destination, true).await?,
                (Some(12), Some("{\"serial\":12}".into())),
                "a component destination without a project pin uses the same project's state"
            );
            let mut release = release;
            let destination_id = release.destination_id;
            release.destination_id = Uuid::now_v7();
            assert!(
                snapshot(&mut conn, &release, &destination, true)
                    .await
                    .is_err()
            );
            release.destination_id = destination_id;
            sqlx::query("UPDATE terraform_state_bindings SET organisation='other-tenant', destination=$2 WHERE state_id=$1")
                .bind(&locator)
                .bind(&destination.name)
                .execute(&mut *conn)
                .await?;
            assert!(
                snapshot(&mut conn, &release, &destination, true)
                    .await
                    .is_err()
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
        change_evidence,
        event_bus::{EventBus, EventPayload},
        integration_events::IntegrationEvents,
        release_jobs::{self, JobScope},
        release_policy::ReleasePolicies,
        release_registry::ReleaseItem,
    },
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

impl TerraformStateStore {
    pub async fn get(&self, project_id: &str) -> anyhow::Result<Option<String>> {
        tracing::debug!(project_id, "get state");
        sqlx::query_scalar(
            "SELECT content FROM terraform_states WHERE state_id = $1 ORDER BY id DESC LIMIT 1",
        )
        .bind(project_id)
        .fetch_optional(&self.db)
        .await
        .context("read terraform state")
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
        let lock: Option<String> = sqlx::query_scalar(
            "SELECT lock_id FROM terraform_state_locks WHERE state_id = $1 FOR SHARE",
        )
        .bind(project_id)
        .fetch_optional(&mut *tx)
        .await
        .context("read terraform state lock")?;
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

        let (owner, bound_at): (String, chrono::DateTime<chrono::Utc>) = sqlx::query_as(
            "SELECT destination, bound_at FROM terraform_state_bindings WHERE state_id = $1",
        )
        .bind(&legacy)
        .fetch_one(&self.db)
        .await
        .context("read legacy terraform state binding")?;

        if owner == destination.name {
            return Ok(legacy);
        }

        let project_uuid: uuid::Uuid = project_id
            .parse()
            .context("terraform state: project id is not a uuid")?;
        let shared: bool = sqlx::query_scalar(
            "SELECT EXISTS (
                 SELECT 1 FROM release_states rs
                 JOIN destinations d ON d.id = rs.destination_id
                 WHERE rs.project_id = $1 AND d.organisation = $2 AND d.name = $3
                   AND rs.completed_at < $4
             )",
        )
        .bind(project_uuid)
        .bind(&destination.organisation)
        .bind(&destination.name)
        .bind(bound_at)
        .fetch_one(&self.db)
        .await
        .context("check for releases under the shared state id")?;

        if shared {
            anyhow::bail!(
                "destination '{}' released this project into environment '{}' while its terraform \
                 state was shared under '{legacy}', which now belongs to destination '{owner}'. A fresh \
                 state here would plan to re-create what already exists (understory-io/forest#285). \
                 Move this destination's resources into their own state by hand first.",
                destination.name,
                destination.environment,
            );
        }

        Ok(Self::destination_state_id(
            &destination.environment,
            project_id,
            &destination.name,
        ))
    }

    pub async fn lookup_state_id(
        &self,
        organisation: &str,
        environment: &str,
        project_id: &str,
        destination: Option<&str>,
    ) -> Result<String, StateLookupError> {
        let mut conn = self
            .db
            .acquire()
            .await
            .map_err(|error| StateLookupError::Internal(error.into()))?;
        Self::lookup_state_id_on(
            &mut conn,
            organisation,
            environment,
            project_id,
            destination,
        )
        .await
    }

    async fn lookup_state_id_on(
        conn: &mut sqlx::PgConnection,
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
        .fetch_optional(&mut *conn)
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
        .fetch_all(&mut *conn)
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
                [] if Self::exists(conn, &legacy)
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
                    && Self::exists(conn, &legacy)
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

    async fn exists(conn: &mut sqlx::PgConnection, state_id: &str) -> anyhow::Result<bool> {
        sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM terraform_states WHERE state_id = $1)
                 OR EXISTS (SELECT 1 FROM terraform_state_locks WHERE state_id = $1)",
        )
        .bind(state_id)
        .fetch_one(conn)
        .await
        .context("check for terraform state")
    }

    pub async fn version(
        &self,
        state_id: &str,
        version: i64,
    ) -> anyhow::Result<Option<(i64, chrono::DateTime<chrono::Utc>, String)>> {
        sqlx::query_as(
            "SELECT id, created_at, content FROM terraform_states
             WHERE state_id = $1 AND ($2::BIGINT = 0 OR id = $2)
             ORDER BY id DESC LIMIT 1",
        )
        .bind(state_id)
        .bind(version)
        .fetch_optional(&self.db)
        .await
        .context("read terraform state version")
    }

    pub async fn versions(
        &self,
        state_id: &str,
        limit: i64,
    ) -> anyhow::Result<Vec<(i64, chrono::DateTime<chrono::Utc>, i64)>> {
        sqlx::query_as(
            "SELECT id, created_at, octet_length(content)::BIGINT AS size
             FROM terraform_states WHERE state_id = $1 ORDER BY id DESC LIMIT $2",
        )
        .bind(state_id)
        .bind(limit)
        .fetch_all(&self.db)
        .await
        .context("list terraform state versions")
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
        sqlx::query_as(
            "SELECT state_id, lock_id, operation, who, info, tf_version, tf_created, path,
                    principal, release_id, replica, acquired_at
             FROM terraform_state_locks WHERE state_id = $1",
        )
        .bind(state_id)
        .fetch_optional(&self.db)
        .await
        .context("read terraform state lock")
    }

    pub async fn force_unlock(&self, state_id: &str) -> anyhow::Result<Option<String>> {
        self.remove_lock(state_id, None).await
    }

    async fn remove_lock(
        &self,
        state_id: &str,
        lock_id: Option<&str>,
    ) -> anyhow::Result<Option<String>> {
        sqlx::query_scalar(
            "DELETE FROM terraform_state_locks
             WHERE state_id = $1 AND ($2::TEXT IS NULL OR lock_id = $2)
             RETURNING lock_id",
        )
        .bind(state_id)
        .bind(lock_id)
        .fetch_optional(&self.db)
        .await
        .context("remove terraform state lock")
    }

    pub async fn release_locks_held_by(
        &self,
        release_id: uuid::Uuid,
    ) -> anyhow::Result<Vec<(String, String)>> {
        let released = sqlx::query_as::<_, (String, String)>(
            "DELETE FROM terraform_state_locks
             WHERE release_id = $1 AND principal LIKE 'release:%' AND replica = $2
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
        sqlx::query_scalar("SELECT lock_id FROM terraform_state_locks WHERE state_id = $1")
            .bind(project_id)
            .fetch_optional(&self.db)
            .await
            .context("read terraform state lock id")
    }

    async fn attempt_lock(
        &self,
        project_id: &str,
        info: &LockInfo,
        verified: &Verified,
    ) -> anyhow::Result<LockState> {
        let mut tx = self.db.begin().await.context("begin lock tx")?;
        let principal = verified.principal.as_str();
        let lock_id = info.id.as_str();
        let holder = Holder::parse(Some(principal));
        let release_id = holder.release_id();
        let replica = holder.replica().map(str::to_string);
        if let Some(job) = job_scope(principal) {
            match job.check(&mut tx).await {
                Ok(()) => {}
                Err(e) if release_jobs::is_fenced(&e) => return Ok(LockState::Fenced),
                Err(e) => return Err(e),
            }
        }

        let existing: Option<bool> = sqlx::query_scalar(
            "SELECT lock_id = $2 AND ($3::TEXT IS NULL OR principal IS NOT DISTINCT FROM $3)
             FROM terraform_state_locks WHERE state_id = $1 FOR UPDATE",
        )
        .bind(project_id)
        .bind(lock_id)
        .bind(verified.scope.required_owner(principal))
        .fetch_optional(&mut *tx)
        .await
        .context("select state lock for update")?;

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

        tx.commit().await.context("commit lock tx")?;
        Ok(outcome)
    }

    async fn attempt_unlock(
        &self,
        project_id: &str,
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

        let deleted = sqlx::query(
            "DELETE FROM terraform_state_locks
             WHERE state_id = $1 AND lock_id = $2
               AND ($3::TEXT IS NULL OR principal = $3)",
        )
        .bind(project_id)
        .bind(lock_id)
        .bind(verified.scope.required_owner(principal))
        .execute(&mut *tx)
        .await
        .context("delete state lock")?
        .rows_affected()
            != 0;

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

    async fn get_state(
        AState(state): AState<State>,
        Path(state_id): Path<String>,
        headers: http::HeaderMap,
    ) -> Result<axum::response::Response, ApiError> {
        Self::authorise(&state, &state_id, &headers, Operation::Get)?;

        let content = match state.terraform_state_store().get(&state_id).await {
            Ok(content) => content,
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
        let Query(req) = match Query::<LockRequest>::try_from_uri(request.uri()) {
            Ok(query) => query,
            Err(error) => return Ok(error.into_response()),
        };
        let (body, headers) = match extract_body::<String>(request).await {
            Ok(extracted) => extracted,
            Err(response) => return Ok(response),
        };
        let verified = Self::authorise(&state, &state_id, &headers, Operation::Write)?;

        if let Err(e) = state
            .terraform_state_store()
            .add(&state_id, &req.lock_id, &body, &verified.principal)
            .await
        {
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
        let (body, headers) = match extract_body::<Bytes>(request).await {
            Ok(extracted) => extracted,
            Err(response) => return Ok(response),
        };
        let verified = Self::authorise(&state, &state_id, &headers, Operation::Lock)?;
        let info: LockInfo = serde_json::from_slice(&body).map_err(|_| ApiError::BadRequest)?;
        if info.id.is_empty() {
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
        let lock = match store.attempt_lock(&state_id, &info, &verified).await {
            Ok(lock) => lock,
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
        let (body, headers) = match extract_body::<Bytes>(request).await {
            Ok(extracted) => extracted,
            Err(response) => return Ok(response),
        };
        let verified = Self::authorise(&state, &state_id, &headers, Operation::Unlock)?;
        let req = LockRequest::parse(&body)?;
        tracing::info!(lock_id = req.lock_id, state_id, "unlocking state");

        let lock = match state
            .terraform_state_store()
            .attempt_unlock(&state_id, &req.lock_id, &verified)
            .await
        {
            Ok(lock) => lock,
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

async fn extract_body<T: FromRequest<()>>(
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

pub enum ApiError {
    BadRequest,
    NotFound,
    InternalServerError,
    Unauthorized,
    Forbidden,
    Conflict,
    Locked,
}

impl IntoResponse for ApiError {
    fn into_response(self) -> axum::response::Response {
        match self {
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
    pub temp: TempDirectories,
    pub artifact_files: StoredArtifactFiles,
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
    let destination_type = destination.destination_type.qualified();

    let items = match forest_domain::artifacts::parse_items(files) {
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
    _temp: GuardedTempDirectory,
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
        match destination
            .metadata
            .get(NORMAL_MODULE_MIRROR_KEY)
            .map(String::as_str)
        {
            None => return Ok(self),
            Some("required") => {}
            Some(_) => anyhow::bail!("{NORMAL_MODULE_MIRROR_KEY} must be required or unset"),
        }
        let environment = destination.environment.clone();
        let (destination_id, project_id) = (release.destination_id, release.project_id);
        // Keep the staging guard alive even if cancellation drops the async caller.
        tokio::task::spawn_blocking(move || {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&self.root, std::fs::Permissions::from_mode(0o700))?;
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
    source_codec: bool,
) -> anyhow::Result<std::borrow::Cow<'a, [u8]>> {
    if source_codec && forest_manifest::native_asset::is_encoded_binary(content) {
        let name = path
            .to_str()
            .and_then(forest_manifest::native_asset::deployment_source)
            .context("invalid binary source path")?;
        forest_manifest::native_asset::source_bytes(name, content).map_err(anyhow::Error::msg)
    } else if (decode_zip || source_codec)
        && path.extension().is_some_and(|ext| ext == "zip")
        && (source_codec || forest_manifest::native_asset::is_encoded_zip(content))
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
    concise: tokio::sync::OnceCell<bool>,
    scratch: Option<std::path::PathBuf>,
    modules: Option<String>,
}

// Distinguish masked new output from rows that need legacy value hiding.
pub(crate) const NATIVE_PLAN_PREFIX: &str = "\u{1e}OpenTofu\n";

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
        let staged = self.stage_source(release, destination, false).await?;
        for dir in &staged.dirs {
            forest_infrastructure::ports::terraform::use_forest_backend(dir)
                .await
                .context("stage Forest Terraform backend")?;
        }
        Ok(staged)
    }

    async fn stage_for_validation(
        &self,
        release: &ReleaseItem,
        destination: &Destination,
    ) -> anyhow::Result<Staged> {
        self.stage_source(release, destination, true).await
    }

    async fn stage_source(
        &self,
        release: &ReleaseItem,
        destination: &Destination,
        decode_zip: bool,
    ) -> anyhow::Result<Staged> {
        let temp = self.temp.create_emphemeral_temp().await?;
        let root: std::path::PathBuf = (*temp).clone();
        let (files, source_codec) = self
            .artifact_files
            .execution_deployment(release.id, release.artifact, &destination.environment)
            .await
            .context("get files for release")?;

        for (path, content) in &files {
            anyhow::ensure!(
                path.components()
                    .all(|part| matches!(part, std::path::Component::Normal(_))),
                "invalid deployment file path"
            );
            let bytes = staged_bytes(path, content, decode_zip, source_codec)?;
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

    async fn emit_preview_event(
        &self,
        release: &ReleaseItem,
        destination: &Destination,
        annotation_id: uuid::Uuid,
        preview: &PullRequestPreview,
        state: &str,
    ) {
        let Some(number) = preview.number else {
            return;
        };
        self.events
            .emit(EventPayload {
                organisation: destination.organisation.clone(),
                project: release.project.clone(),
                resource_type: "github_pr_observation",
                action: "preview_plan_updated",
                resource_id: number.to_string(),
                metadata: preview.event_metadata(
                    annotation_id.to_string(),
                    &release.project,
                    &destination.environment,
                    &destination.name,
                    state,
                ),
            })
            .await;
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
        let started = Instant::now();
        let staged = self.stage(release, destination).await?;
        log_plan_timing(logger, "stage source", started);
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

        // Count from the saved plan even on exit 0; never infer counts from log text.
        let shown = timed_show_plan(
            logger,
            destination,
            &staged.dirs[0],
            &env,
            Some(POLICY_SHOW_TIMEOUT),
        )
        .await
        .ok();
        let report = shown
            .as_ref()
            .and_then(|plan| self.preview_report(destination, plan, &outputs[0].1).ok());
        let (totals, excerpt) = match report {
            Some(report) => (
                Some(report.totals),
                Some((report.summary_json, report.diff_json)),
            ),
            None => (None, None),
        };
        let display = Some(forest_persistence::repositories::pr_preview::ReleasePlan {
            step: release.id,
            excerpt,
        });

        let started = Instant::now();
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
        log_plan_timing(logger, "save plan", started);
        let started = Instant::now();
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

        log_plan_timing(logger, "record policy input", started);
        let output = join_plan_outputs(outputs);
        let output = if destroy {
            format!(
                "⚠ DESTROY PLAN — approving this removes everything shown below, and the deploy \
                 stage applies it as-is.\n\n{output}"
            )
        } else {
            output
        };
        Ok(match totals {
            Some(totals) => format!("{NATIVE_PLAN_PREFIX}{totals}\n\n{output}"),
            None => format!("{NATIVE_PLAN_PREFIX}{output}"),
        })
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
            match reduce_saved_roots(logger, destination, env, dirs, saved, shown).await {
                Ok(plan) => Ok(plan),
                Err(error) if error.is::<tokio::time::error::Elapsed>() => {
                    Err("reading the plan timed out")
                }
                Err(_)
                    if crate::release_drain::interrupt_signal()
                        .is_some_and(|interrupt| interrupt.is_cancelled()) =>
                {
                    Err("the server is draining")
                }
                Err(_) => Err("the plan could not be read as JSON"),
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

fn log_plan_timing(logger: &DestinationLogger, phase: &str, started: Instant) {
    logger.log_stdout(&format!(
        "forest: Terraform {phase} took {} ms",
        started.elapsed().as_millis()
    ));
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
        let started = Instant::now();
        init(logger, destination, dir, env)
            .await
            .context("terraform init")?;
        log_plan_timing(logger, "init", started);

        let started = Instant::now();
        let (code, output) = run_command_status(logger, destination, dir, env, &plan_args)
            .await
            .context("terraform plan")?;
        log_plan_timing(logger, "plan", started);
        let has_changes = match code {
            0 => false,
            2 => true,
            other => anyhow::bail!("terraform plan failed: {other}"),
        };

        let started = Instant::now();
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

        log_plan_timing(logger, "read saved plan", started);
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
    logger: &DestinationLogger,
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
            raw = timed_show_plan(logger, destination, dir, env, Some(POLICY_SHOW_TIMEOUT)).await?;
            &raw
        };
        plans.push(forest_policy::reduce(plan)?);
    }
    Ok(forest_policy::Plan::merge(plans))
}

async fn timed_show_plan(
    logger: &DestinationLogger,
    destination: &Destination,
    dir: &std::path::Path,
    env: &RunEnv,
    timeout: Option<std::time::Duration>,
) -> anyhow::Result<serde_json::Value> {
    let started = Instant::now();
    let show = show_plan(destination, dir, env);
    let result = if let Some(timeout) = timeout {
        tokio::time::timeout(timeout, show)
            .await
            .map_err(anyhow::Error::from)
            .and_then(|result| result)
    } else {
        show.await
    };
    log_plan_timing(logger, "show JSON", started);
    result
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
    anyhow::ensure!(
        output.status.success(),
        "terraform show -json failed: {}",
        output.status.code().unwrap_or(-1)
    );
    serde_json::from_slice(&output.stdout).context("parse terraform show -json")
}

async fn run_command_status(
    logger: &DestinationLogger,
    destination: &Destination,
    path: &std::path::Path,
    tf_envs: &RunEnv,
    args: &[&str],
) -> anyhow::Result<(i32, String)> {
    run_logged(
        logger,
        destination,
        path,
        tf_envs,
        args,
        Capture::Stdout,
        false,
    )
    .await
}

#[derive(Clone, Copy)]
enum Capture {
    None,
    Stdout,
    Both,
}

async fn run_logged(
    logger: &DestinationLogger,
    destination: &Destination,
    path: &std::path::Path,
    tf_envs: &RunEnv,
    args: &[&str],
    capture: Capture,
    proposed: bool,
) -> anyhow::Result<(i32, String)> {
    crate::release_drain::ensure_not_interrupted()?;
    let (mut command, _inputs) =
        logged_command(logger, destination, path, tf_envs, args, proposed).await?;
    let masks = logger.masks().extended(
        command
            .as_std()
            .get_envs()
            .filter(|(key, _)| {
                matches!(
                    key.to_str(),
                    Some("TF_HTTP_PASSWORD" | "AWS_CONTAINER_AUTHORIZATION_TOKEN")
                )
            })
            .filter_map(|(_, value)| Some(zeroize::Zeroizing::new(value?.to_str()?.to_owned()))),
    );
    lock_plugin_cache(&mut command, args).await?;
    let mut proc = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .process_group(0)
        .spawn()?;
    drop(command);
    let mut group = ProcessGroupGuard {
        pgid: proc.id().and_then(|id| i32::try_from(id).ok()),
    };
    let stdout = proc.stdout.take().context("missing terraform stdout")?;
    let stderr = proc.stderr.take().context("missing terraform stderr")?;
    let logger = (proposed || tf_envs.scratch.is_none()).then_some(logger);
    let (exit, mut output, errors) = tokio::try_join!(
        group.wait_and_close_pipes(&mut proc),
        stream_output(
            stdout,
            logger,
            &masks,
            LogChannel::Stdout,
            !matches!(capture, Capture::None)
        ),
        stream_output(
            stderr,
            logger,
            &masks,
            LogChannel::Stderr,
            matches!(capture, Capture::Both)
        ),
    )?;
    output.push_str(&errors);
    Ok((exit.code().unwrap_or(-1), output))
}

async fn stream_output(
    reader: impl AsyncRead + Unpin,
    logger: Option<&DestinationLogger>,
    masks: &Masks,
    channel: LogChannel,
    capture: bool,
) -> anyhow::Result<String> {
    let mut reader = BufReader::new(reader);
    let mut pending = Vec::new();
    let mut captured = String::new();
    loop {
        let n = reader.read_until(b'\n', &mut pending).await?;
        if pending.is_empty() {
            return Ok(captured);
        }
        let text = String::from_utf8_lossy(&pending);
        if n != 0 && text.ends_with('\n') && masks.awaits_more(&text) {
            continue;
        }
        let text = masks.apply(&text);
        if let Some(logger) = logger {
            for line in text.split_terminator('\n') {
                logger.log_native(channel, line.to_owned());
            }
        }
        if capture {
            captured.push_str(&text);
        }
        pending.clear();
    }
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
    let (code, output) = run_logged(
        logger,
        destination,
        dir,
        env,
        &["init", "-input=false", "-lockfile=readonly"],
        Capture::Both,
        false,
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

impl ProcessGroupGuard {
    async fn wait_and_close_pipes(
        &mut self,
        child: &mut tokio::process::Child,
    ) -> anyhow::Result<std::process::ExitStatus> {
        let status = crate::release_drain::wait_interruptible(child)
            .await
            .context("terraform failed")?;
        // A provider can outlive the CLI and hold a pipe open. Close those
        // writers before waiting for EOF, then drain bytes already written.
        kill_process_group(self.pgid.take());
        Ok(status)
    }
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
    lock_plugin_cache(&mut cmd, args).await?;
    let mut child = cmd.spawn().context("start terraform validation")?;
    drop(cmd);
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
    let (code, _) = run_logged(
        logger,
        destination,
        path,
        tf_envs,
        args,
        Capture::None,
        false,
    )
    .await?;
    anyhow::ensure!(code == 0, "terraform failed: {code}");
    Ok(())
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
    let (&operation, flags) = args
        .split_first()
        .expect("Terraform command requires a verb");
    let mut cmd = command(destination, path, tf_envs).await;
    let inputs =
        crate::secret_refs::stage_phase_inputs(destination, path, Some(operation), proposed)
            .await?;
    if operation == "init" {
        if let Some(engine) = &tf_envs.engine {
            logger.log_stdout(&format!("forest: verified engine {}", engine.identity()));
        }
        crate::secret_refs::set_module_fetch_env(&mut cmd);
    }

    cmd.arg(operation);
    if matches!(operation, "plan" | "apply") && use_concise(&cmd, tf_envs).await {
        cmd.arg("-concise");
    }
    if let Some(inputs) = &inputs {
        cmd.arg("-var-file").arg(inputs.path());
    }
    cmd.args(flags).arg("-no-color");
    Ok((cmd, inputs))
}

async fn use_concise(cmd: &tokio::process::Command, env: &RunEnv) -> bool {
    let cmd = cmd.as_std();
    let program = std::path::Path::new(cmd.get_program());
    let path = cmd
        .get_envs()
        .find_map(|(key, value)| (key == "PATH").then_some(value).flatten());
    let probe = || supports_concise(cmd.get_program(), cmd.get_current_dir(), path);

    // Relative program paths or PATH entries can select a different engine per root.
    if program.is_absolute()
        || (program.components().count() == 1
            && path.is_none_or(|path| std::env::split_paths(path).all(|p| p.is_absolute())))
    {
        *env.concise.get_or_init(probe).await
    } else {
        probe().await
    }
}

async fn supports_concise(
    program: &std::ffi::OsStr,
    dir: Option<&std::path::Path>,
    path: Option<&std::ffi::OsStr>,
) -> bool {
    // Terraform rejects this flag. Match the real command's executable lookup
    // without passing backend or provider credentials to the version check.
    let mut command = tokio::process::Command::new(program);
    if let Some(dir) = dir {
        command.current_dir(dir);
    }
    command
        .env_clear()
        .envs(path.map(|path| ("PATH", path)))
        .env("CHECKPOINT_DISABLE", "1")
        .arg("version")
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let Ok(Ok(output)) =
        tokio::time::timeout(std::time::Duration::from_secs(2), command.output()).await
    else {
        return false;
    };
    output.status.success()
        && std::str::from_utf8(&output.stdout)
            .ok()
            .and_then(|report| report.lines().next()?.strip_prefix("OpenTofu v"))
            .and_then(|version| semver::Version::parse(version).ok())
            .is_some_and(|version| version >= semver::Version::new(1, 7, 0))
}

fn http_backend_protocol(cmd: &mut tokio::process::Command) {
    cmd.env("TF_HTTP_LOCK_METHOD", "POST")
        .env("TF_HTTP_UNLOCK_METHOD", "POST")
        .env("TF_HTTP_USERNAME", "forest-terraform-v1");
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

    let override_parallelism = parallelism(destination);
    cmd.env(
        "TF_CLI_ARGS_plan",
        format!(
            "-parallelism={}",
            override_parallelism.unwrap_or(DEFAULT_PLAN_PARALLELISM)
        ),
    );
    if let Some(n) = override_parallelism {
        cmd.env("TF_CLI_ARGS_apply", format!("-parallelism={n}"));
    }

    for (k, v) in &destination.metadata {
        if k != PROFILE_KEY
            && k != PLAN_EXCERPT_KEY
            && k != crate::services::release_policy::MERGE_AUTO_APPROVAL_KEY
            && k != NORMAL_MODULE_MIRROR_KEY
            && k != crate::secret_refs::GITHUB_MODULES
            && (!split
                || (!crate::secret_refs::phase_metadata_key(k)
                    && k != forest_domain::pr_preview::GITHUB_SOURCE))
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

const DEFAULT_PLAN_PARALLELISM: u32 = 64;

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
    let dir = match std::path::absolute(&dir) {
        Ok(dir) => dir,
        Err(e) => {
            tracing::warn!(dir = %dir.display(), "terraform plugin cache path unavailable: {e}");
            return None;
        }
    };
    match tokio::fs::create_dir_all(&dir).await {
        Ok(()) => Some(dir),
        Err(e) => {
            tracing::warn!(dir = %dir.display(), "terraform plugin cache unavailable, downloading providers per run: {e}");
            None
        }
    }
}

/// Serialize init writers across processes, not just tasks: nextest and
/// embedded workers can both share this directory. The file stays in place
/// so all contenders lock the same inode.
async fn lock_plugin_cache(cmd: &mut tokio::process::Command, args: &[&str]) -> anyhow::Result<()> {
    if args.first() != Some(&"init") {
        return Ok(());
    }
    let Some(cache) = cmd
        .as_std()
        .get_envs()
        .find_map(|(key, value)| (key == "TF_PLUGIN_CACHE_DIR").then_some(value).flatten())
    else {
        return Ok(());
    };

    let file = tokio::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(std::path::Path::new(cache).join(".forest-init.lock"))
        .await
        .context("open terraform plugin cache lock")?
        .into_std()
        .await;
    loop {
        crate::release_drain::ensure_not_interrupted()?;
        match file.try_lock() {
            Ok(()) => break,
            Err(std::fs::TryLockError::WouldBlock) => {
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
            Err(error) => return Err(error).context("lock terraform plugin cache"),
        }
    }

    // The child retains the same locked file description after exec. The
    // parent's command can drop after spawn, even if the child has not exited.
    // SAFETY: the command owns the file; only the forked child clears CLOEXEC,
    // using an async-signal-safe syscall.
    unsafe {
        cmd.pre_exec(move || {
            if libc::fcntl(file.as_raw_fd(), libc::F_SETFD, 0) == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    Ok(())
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
                name: crate::services::release_policy::MERGE_AUTO_APPROVAL_KEY.into(),
                label: "Merge plan approval".into(),
                description: "\"on-merge\" auto-approves a successful plan from a verified GitHub \
                              merge, regardless of planned actions. Otherwise approval stays \
                              manual. Pull request previews never apply."
                    .into(),
                required: false,
                field_type: "text".into(),
                default_value: String::new(),
                sensitive: false,
            },
            forest_models::MetadataFieldSchema {
                name: "tf_parallelism".into(),
                label: "Parallelism".into(),
                description: format!(
                    "Overrides concurrent resource operations for plan and apply. \
                     Unset: {DEFAULT_PLAN_PARALLELISM} for plan, engine default for apply."
                ),
                required: false,
                field_type: "number".into(),
                default_value: String::new(),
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
        crate::secret_refs::require_phase(
            &destination.metadata,
            crate::secret_refs::TerraformPhase::Apply,
        )?;
        let github = proposed::enabled(destination);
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
        self.refuse_without_approved_plan(release).await?;

        let _slot = terraform_slot(logger).await?;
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
        crate::secret_refs::require_phase(
            &destination.metadata,
            crate::secret_refs::TerraformPhase::Apply,
        )?;
        let github = proposed::enabled(destination);
        if github {
            self.refuse_proposed_apply(release).await?;
        }
        let (intent, dest) = (release.release_intent_id, release.destination_id);
        let _slot = terraform_slot(logger).await?;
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
        crate::secret_refs::require_phase(
            &destination.metadata,
            crate::secret_refs::TerraformPhase::Plan,
        )?;
        if proposed::enabled(destination) {
            self.refuse_proposed_apply(release).await?;
        }
        let destroy = self.plans.intent_destroys(intent, dest).await?;
        let _slot = terraform_slot(logger).await?;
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
        self.validate_roots(logger, release, destination).await
    }

    async fn plan(
        &self,
        logger: &DestinationLogger,
        release: &ReleaseItem,
        destination: &Destination,
    ) -> anyhow::Result<Option<String>> {
        crate::secret_refs::require_phase(
            &destination.metadata,
            crate::secret_refs::TerraformPhase::Plan,
        )?;
        let _slot = terraform_slot(logger).await?;
        if let Some((annotation_id, preview)) = self.preview_metadata(release).await? {
            return self
                .run_proposed_plan(logger, release, destination, annotation_id, &preview)
                .await
                .map(Some);
        }
        let output = self
            .plan_and_save(logger, release, destination)
            .await
            .context("terraform plan failed")?;

        Ok(Some(output))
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
        crate::secret_refs::require_phase(
            &destination.metadata,
            crate::secret_refs::TerraformPhase::Plan,
        )?;
        let _slot = terraform_slot(logger).await?;
        let env = self.backend_env(deployed, destination).await?;
        let staged = self.stage(deployed, destination).await?;
        let reports = drift_roots(logger, destination, &env, &staged.root, &staged.dirs).await?;
        Ok(Some(reports))
    }
}

/// Every Terraform run on this process holds a slot, so a burst of releases
/// queues instead of starving each other's providers of CPU and memory. The
/// wait counts toward the release's run cap and ends on interruption.
async fn terraform_slot(
    logger: &DestinationLogger,
) -> anyhow::Result<tokio::sync::SemaphorePermit<'static>> {
    static SLOTS: std::sync::OnceLock<tokio::sync::Semaphore> = std::sync::OnceLock::new();
    let slots = SLOTS.get_or_init(|| {
        tokio::sync::Semaphore::new(
            std::env::var("FOREST_TERRAFORM_MAX_CONCURRENT")
                .ok()
                .and_then(|value| value.parse().ok())
                .filter(|slots: &usize| *slots > 0)
                .unwrap_or(2)
                .min(tokio::sync::Semaphore::MAX_PERMITS),
        )
    });
    crate::release_drain::ensure_not_interrupted()?;
    if let Ok(permit) = slots.try_acquire() {
        return Ok(permit);
    }
    logger.log_stdout("forest: waiting for another Terraform run on this worker to finish");
    let permit = match crate::release_drain::interrupt_signal() {
        Some(interrupt) => tokio::select! {
            biased;
            _ = interrupt.cancelled() => None,
            permit = slots.acquire() => Some(permit),
        },
        None => Some(slots.acquire().await),
    };
    crate::release_drain::ensure_not_interrupted()?;
    Ok(permit
        .context("interrupted while waiting for a Terraform slot")?
        .expect("the Terraform slots are never closed"))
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
    use std::collections::{BTreeMap, HashMap};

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
    async fn private_inputs_preserve_sensitive_saved_values_and_reload_ephemeral_values(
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
            ("forest_pr_plan_excerpt", "true"),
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
variable "durable" {
  type = string
  sensitive = true
}
resource "terraform_data" "fixture" {
  input = var.durable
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
                r#"{"payload":{"token":"plan-secret-fixture"},"durable":"persistent-fixture"} "#,
            ),
            ("mailgun-read-token", "synthetic-mailgun-read"),
            (
                "forest-core-dev-inputs-apply",
                r#"{"payload":{"token":"initial-apply-input-fixture"},"durable":"persistent-fixture"}"#,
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
                let (report, display) =
                    proposed::plan_on_snapshot(&logger, &destination, root, &env).await?;
                assert!(report.pointer("/variables/payload").is_none());
                assert_eq!(
                    report
                        .pointer("/variables/durable/value")
                        .and_then(serde_json::Value::as_str),
                    Some("persistent-fixture")
                );
                assert!(display.contains("(sensitive value)"));
                assert!(!display.contains("persistent-fixture"));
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
            r#"{"payload":{"token":"preview-input-fixture"},"durable":"preview-persistent-fixture"}"#,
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
                r#"{"variable":{"durable":{"sensitive":false}}}"#,
            )
            .await?;
            let args = ["plan", "-input=false", "-out", PLAN_FILE];
            let fault = run_command(&logger, &destination, root, &env, &args)
                .await
                .unwrap_err();
            assert!(
                fault
                    .to_string()
                    .contains("requires literal sensitive = true")
            );
            assert!(!root.join(PLAN_FILE).exists());
            tokio::fs::remove_file(root.join("override.tf.json")).await?;
            let (code, output) =
                run_command_status(&logger, &destination, root, &env, &args).await?;
            assert_eq!(code, 0);
            assert!(output.contains("Plan: 1 to add, 0 to change, 0 to destroy."));
            assert!(!output.contains("plan-secret-fixture"));
            assert!(!output.contains("persistent-fixture"));
            let plan_json = show_plan(&destination, root, &env).await?;
            assert!(plan_json.pointer("/variables/payload").is_none());
            assert_eq!(
                plan_json
                    .pointer("/variables/durable/value")
                    .and_then(serde_json::Value::as_str),
                Some("persistent-fixture")
            );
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
            r#"{"payload":{"token":"apply-secret-fixture${literal}"},"durable":"persistent-fixture"}"#,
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
        let state = tokio::fs::read_to_string(root.join("terraform.tfstate")).await?;
        assert!(state.contains("persistent-fixture"));
        assert!(!state.contains("apply-secret-fixture"));
        Ok(())
    }

    #[test]
    fn validation_stage_decodes_pinned_zip_envelopes() {
        let raw = b"PKopaque";
        let wire =
            forest_manifest::native_asset::encode_zip("asset.zip", raw).expect("encode asset");
        let path = std::path::Path::new("shared/^shared$/forest/terraform@1/asset.zip");
        assert_eq!(
            staged_bytes(path, &wire, true, false).unwrap().as_ref(),
            raw.as_slice()
        );
        assert_eq!(
            staged_bytes(path, "raw text", true, false)
                .unwrap()
                .as_ref(),
            b"raw text".as_slice()
        );
        assert!(staged_bytes(path, "raw text", false, true).is_err());
        assert_eq!(
            staged_bytes(path, &wire, false, true).unwrap().as_ref(),
            raw
        );
        assert_eq!(
            staged_bytes(path, "raw text", false, false)
                .unwrap()
                .as_ref(),
            b"raw text".as_slice()
        );
    }

    #[test]
    fn validation_and_release_materialize_the_same_opaque_source_bytes() {
        let path = std::path::Path::new("prod/^example$/forest/terraform@1/assets/icon.png");
        let bytes = [0x89, b'P', b'N', b'G', 0x00, 0xff];
        let wire = forest_manifest::native_asset::encode_source("assets/icon.png", bytes.to_vec())
            .unwrap();
        assert_eq!(
            staged_bytes(path, &wire, true, true).unwrap().as_ref(),
            bytes
        );
        assert_eq!(
            staged_bytes(path, &wire, false, true).unwrap().as_ref(),
            bytes
        );
        let literal = "forest-source-binary-v1:4142";
        assert_eq!(
            staged_bytes(path, literal, false, false).unwrap().as_ref(),
            literal.as_bytes()
        );
        assert!(
            staged_bytes(
                std::path::Path::new("prod/^example$/forest/terraform@1/../bad"),
                &wire,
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
    async fn mirrored_tofu() -> (tempfile::TempDir, Destination, RunEnv, String) {
        use sha2::{Digest, Sha256};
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
        (mirror, dest, env, version.to_owned())
    }

    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    #[tokio::test]
    async fn a_mirrored_engine_plans_applies_and_checks_drift_with_the_approved_lock() {
        let _exe = TERRAFORM_EXE_LOCK.lock().await;
        let (_mirror, dest, env, version) = mirrored_tofu().await;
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

    #[tokio::test]
    async fn a_running_init_keeps_its_cache_locked_after_the_parent_drops_the_command() {
        let cache = tempfile::tempdir().unwrap();
        let mut command = tokio::process::Command::new("cat");
        command
            .env("TF_PLUGIN_CACHE_DIR", cache.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .kill_on_drop(true);
        lock_plugin_cache(&mut command, &["init"]).await.unwrap();
        let mut child = command.spawn().unwrap();
        drop(command);

        let contender = std::fs::OpenOptions::new()
            .write(true)
            .open(cache.path().join(".forest-init.lock"))
            .unwrap();
        assert!(matches!(
            contender.try_lock(),
            Err(std::fs::TryLockError::WouldBlock)
        ));

        child.kill().await.unwrap();
        contender
            .try_lock()
            .expect("another init can start once the process exits");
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

    #[cfg(unix)]
    #[tokio::test]
    async fn relative_engine_paths_do_not_reuse_another_roots_capabilities() -> anyhow::Result<()> {
        use std::os::unix::fs::PermissionsExt;

        let env = RunEnv::default();
        for (banner, concise) in [("OpenTofu v1.13.11", true), ("Terraform v1.14.0", false)] {
            let root = tempfile::tempdir()?;
            let engine = root.path().join("engine");
            std::fs::write(&engine, format!("#!/bin/sh\nprintf '%s\\n' '{banner}'\n"))?;
            std::fs::set_permissions(&engine, std::fs::Permissions::from_mode(0o700))?;
            let mut command = tokio::process::Command::new("./engine");
            command.current_dir(root.path());
            assert_eq!(use_concise(&command, &env).await, concise);
        }
        Ok(())
    }

    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    #[tokio::test]
    async fn opentofu_keeps_results_without_resource_progress() -> anyhow::Result<()> {
        let _exe = TERRAFORM_EXE_LOCK.lock().await;
        let (_mirror, dest, env, _) = mirrored_tofu().await;
        let logger = DestinationLogger::detached();
        let state = tempfile::tempdir()?;
        let (_root, dirs) = lay_out(state.path(), "approved");
        let dir = &dirs[0];

        std::fs::write(dir.join(LOCK_FILE), "# no providers\n")?;
        init(&logger, &dest, dir, &env).await?;
        let plan = ["plan", "-target=terraform_data.x", "-out", PLAN_FILE];
        let (code, output) =
            run_logged(&logger, &dest, dir, &env, &plan, Capture::Both, false).await?;
        assert_eq!(code, 0);
        assert!(output.contains("terraform_data.x will be created"));
        assert!(output.contains("Plan: 1 to add, 0 to change, 0 to destroy."));
        assert!(output.contains("Warning:"));

        let apply = ["apply", PLAN_FILE];
        let (code, output) =
            run_logged(&logger, &dest, dir, &env, &apply, Capture::Both, false).await?;
        assert_eq!(code, 0);
        assert!(output.contains("Apply complete! Resources: 1 added, 0 changed, 0 destroyed."));
        assert!(!output.contains("Creating..."));

        let (code, output) =
            run_command_status(&logger, &dest, dir, &env, &["plan", "-input=false"]).await?;
        assert_eq!(code, 0);
        assert!(output.contains("No changes."));
        assert!(!output.contains("Refreshing state"));

        let (code, output) =
            run_logged(&logger, &dest, dir, &env, &apply, Capture::Both, false).await?;
        assert_ne!(code, 0);
        assert!(output.contains("Error: Saved plan is stale"));
        Ok(())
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

        let plan = reduce_saved_roots(&logger, &dest, &RunEnv::default(), &dirs, &saved, None)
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
        assert!(report.diff_json.contains("No changes"));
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
    async fn terraform_exit_drains_output_even_when_a_descendant_holds_the_pipe()
    -> anyhow::Result<()> {
        let mut child = tokio::process::Command::new("sh")
            .args(["-c", "sleep 30 & printf native"])
            .process_group(0)
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        let mut group = ProcessGroupGuard {
            pgid: child.id().and_then(|id| i32::try_from(id).ok()),
        };
        let mut stdout = child.stdout.take().context("missing output pipe")?;
        let mut output = String::new();
        let (status, _) = tokio::time::timeout(std::time::Duration::from_secs(2), async {
            tokio::try_join!(group.wait_and_close_pipes(&mut child), async {
                Ok::<_, anyhow::Error>(stdout.read_to_string(&mut output).await?)
            },)
        })
        .await??;
        assert!(status.success());
        assert_eq!(output, "native");
        Ok(())
    }

    #[tokio::test]
    async fn output_streams_before_exit_without_leaking_a_multiline_match() -> anyhow::Result<()> {
        let (mut writer, reader) = tokio::io::duplex(16);
        let (logger, mut events) = DestinationLogger::for_test();
        let masks = Masks::new([zeroize::Zeroizing::new("one\ntwo".to_owned())]);
        let (output, ()) = tokio::try_join!(
            stream_output(reader, Some(&logger), &masks, LogChannel::Stdout, true),
            async {
                writer.write_all(b"\nrefresh\n").await?;
                for expected in ["", "refresh"] {
                    let event =
                        tokio::time::timeout(std::time::Duration::from_secs(2), events.recv())
                            .await?
                            .context("output did not stream")?;
                    assert_eq!(event, (LogChannel::Stdout, expected.to_owned(), true));
                }
                writer.write_all(b"prefix one\n").await?;
                writer.write_all(b"two suffix\nlast").await?;
                writer.shutdown().await?;
                Ok::<_, anyhow::Error>(())
            }
        )?;
        assert_eq!(output, "\nrefresh\nprefix *** suffix\nlast");
        let (_, masked, _) = events.recv().await.context("masked line not streamed")?;
        assert_eq!(masked, "prefix *** suffix");
        Ok(())
    }

    #[tokio::test]
    async fn a_plan_keeps_native_output_layout_and_masks_a_known_credential() {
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
        let logger =
            DestinationLogger::detached().with_masks(Masks::new([zeroize::Zeroizing::new(
                "plain-output-credential".to_owned(),
            )]));
        let (outputs, _) = plan_roots(
            &logger,
            &destination_with(&[]),
            &RunEnv::default(),
            root.path(),
            &dirs,
            false,
        )
        .await
        .expect("plan");
        let plan = &outputs[0].1;
        assert!(plan.contains("Changes to Outputs:\n  + service_user = {"));
        assert!(plan.contains(r#"access_key = "***""#));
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
