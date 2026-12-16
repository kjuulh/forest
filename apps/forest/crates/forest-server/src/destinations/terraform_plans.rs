use anyhow::Context;
use forest_persistence::repositories::pr_preview::{ReleasePlan, record_release_plan};
use sqlx::PgPool;
use uuid::Uuid;

use crate::services::release_jobs::JobScope;

pub const PLAN_RETENTION_DAYS: i32 = 7;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedPlan {
    pub work_dir: String,
    pub plan: Vec<u8>,
    pub lock_file: Option<String>,
    pub has_changes: bool,
}

#[derive(Clone)]
pub struct TerraformPlanStore {
    db: PgPool,
}

impl TerraformPlanStore {
    pub fn new(db: PgPool) -> Self {
        Self { db }
    }

    pub async fn save(
        &self,
        release_intent_id: Uuid,
        destination_id: Uuid,
        plans: &[SavedPlan],
    ) -> anyhow::Result<()> {
        self.save_fenced(release_intent_id, destination_id, plans, None, None)
            .await
    }

    pub async fn save_fenced(
        &self,
        release_intent_id: Uuid,
        destination_id: Uuid,
        plans: &[SavedPlan],
        job: Option<&JobScope>,
        display: Option<ReleasePlan>,
    ) -> anyhow::Result<()> {
        let mut tx = self.db.begin().await.context("begin save plans")?;
        if let Some(job) = job {
            job.check(&mut tx).await?;
        }

        sqlx::query!(
            "DELETE FROM terraform_plans WHERE release_intent_id = $1 AND destination_id = $2",
            release_intent_id,
            destination_id,
        )
        .execute(&mut *tx)
        .await
        .context("clear previous plans")?;

        for plan in plans {
            sqlx::query!(
                r#"
                    INSERT INTO terraform_plans
                        (release_intent_id, destination_id, work_dir, plan, lock_file, has_changes)
                    VALUES ($1, $2, $3, $4, $5, $6)
                "#,
                release_intent_id,
                destination_id,
                plan.work_dir,
                plan.plan,
                plan.lock_file,
                plan.has_changes,
            )
            .execute(&mut *tx)
            .await
            .context("insert plan")?;
        }

        sqlx::query!(
            "DELETE FROM terraform_plans WHERE created_at < now() - make_interval(days => $1)",
            PLAN_RETENTION_DAYS,
        )
        .execute(&mut *tx)
        .await
        .context("prune old plans")?;

        if let Some(display) = display {
            record_release_plan(&mut tx, release_intent_id, destination_id, &display).await?;
        }
        tx.commit().await.context("commit save plans")?;
        Ok(())
    }

    pub(crate) async fn has_saved(
        &self,
        release_intent_id: Uuid,
        destination_id: Uuid,
    ) -> anyhow::Result<bool> {
        sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM terraform_plans WHERE release_intent_id = $1 AND destination_id = $2)",
        )
        .bind(release_intent_id)
        .bind(destination_id)
        .fetch_one(&self.db)
        .await
        .context("check for a saved Terraform plan")
    }

    pub async fn load(
        &self,
        release_intent_id: Uuid,
        destination_id: Uuid,
    ) -> anyhow::Result<Vec<SavedPlan>> {
        let rows = sqlx::query!(
            r#"
                SELECT work_dir, plan, lock_file, has_changes
                FROM terraform_plans
                WHERE release_intent_id = $1 AND destination_id = $2
                ORDER BY work_dir
            "#,
            release_intent_id,
            destination_id,
        )
        .fetch_all(&self.db)
        .await
        .context("load plans")?;

        Ok(rows
            .into_iter()
            .map(|r| SavedPlan {
                work_dir: r.work_dir,
                plan: r.plan,
                lock_file: r.lock_file,
                has_changes: r.has_changes.unwrap_or(true),
            })
            .collect())
    }

    pub async fn discard(
        &self,
        release_intent_id: Uuid,
        destination_id: Uuid,
    ) -> anyhow::Result<()> {
        self.discard_fenced(release_intent_id, destination_id, None)
            .await
    }

    /// Refused once `job` no longer holds its lease: the attempt that takes
    /// over may still need the plan.
    pub async fn discard_fenced(
        &self,
        release_intent_id: Uuid,
        destination_id: Uuid,
        job: Option<&JobScope>,
    ) -> anyhow::Result<()> {
        let mut tx = self.db.begin().await.context("begin discard plans")?;
        if let Some(job) = job {
            job.check_leased(&mut tx).await?;
        }
        sqlx::query!(
            "DELETE FROM terraform_plans WHERE release_intent_id = $1 AND destination_id = $2",
            release_intent_id,
            destination_id,
        )
        .execute(&mut *tx)
        .await
        .context("discard plans")?;
        tx.commit().await.context("commit discard plans")?;
        Ok(())
    }

    pub async fn intent_destroys(
        &self,
        release_intent_id: Uuid,
        destination_id: Uuid,
    ) -> anyhow::Result<bool> {
        let plan_release = sqlx::query_scalar!(
            "SELECT release_id FROM release_states
             WHERE release_intent_id = $1 AND destination_id = $2 AND mode = 'plan'
             ORDER BY queued_at DESC
             LIMIT 1",
            release_intent_id,
            destination_id,
        )
        .fetch_optional(&self.db)
        .await
        .context("look up the intent's plan stage release")?;
        match plan_release {
            Some(release_id) => self.is_destroy_plan(release_id).await,
            None => Ok(false),
        }
    }

    pub async fn is_destroy_plan(&self, release_id: Uuid) -> anyhow::Result<bool> {
        let row = sqlx::query!(
            r#"
                SELECT rs.stage_id, ri.stages
                FROM release_states rs
                JOIN release_intents ri ON ri.id = rs.release_intent_id
                WHERE rs.release_id = $1
            "#,
            release_id,
        )
        .fetch_optional(&self.db)
        .await
        .context("look up the release's stage")?;

        let Some(row) = row else { return Ok(false) };
        let (Some(stage_id), Some(stages)) = (row.stage_id, row.stages) else {
            return Ok(false);
        };
        stage_is_destroy(&stages, &stage_id)
    }

    pub async fn plan_stage_ran(
        &self,
        release_intent_id: Uuid,
        destination_id: Uuid,
    ) -> anyhow::Result<bool> {
        let ran = sqlx::query_scalar!(
            r#"
                SELECT EXISTS (
                    SELECT 1 FROM release_states
                    WHERE release_intent_id = $1 AND destination_id = $2 AND mode = 'plan'
                ) AS "ran!"
            "#,
            release_intent_id,
            destination_id,
        )
        .fetch_one(&self.db)
        .await
        .context("look up plan stage")?;
        Ok(ran)
    }
}

fn stage_is_destroy(stages: &serde_json::Value, stage_id: &str) -> anyhow::Result<bool> {
    use forest_domain::release_pipelines::{PipelineStages, StageConfig};

    let stages: PipelineStages =
        serde_json::from_value(stages.clone()).context("parse the intent's pipeline stages")?;
    Ok(matches!(
        stages.get(stage_id).map(|s| &s.config),
        Some(StageConfig::Plan { destroy: true, .. })
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn store() -> TerraformPlanStore {
        let url = std::env::var("DATABASE_URL").expect("DATABASE_URL — see apps/forest/CLAUDE.md");
        let db = PgPool::connect(&url).await.expect("connect");
        TerraformPlanStore::new(db)
    }

    fn plan(dir: &str, bytes: &[u8]) -> SavedPlan {
        SavedPlan {
            work_dir: dir.into(),
            plan: bytes.to_vec(),
            lock_file: Some(format!("# lock for {dir}")),
            has_changes: true,
        }
    }

    #[tokio::test]
    async fn a_saved_plan_round_trips_byte_for_byte() {
        let store = store().await;
        let (intent, dest) = (Uuid::now_v7(), Uuid::now_v7());
        let bytes = [0x50, 0x4b, 0x03, 0x04, 0xff, 0x00, 0xfe];

        store
            .save(intent, dest, &[plan("dev/x/forest/terraform@1", &bytes)])
            .await
            .unwrap();

        assert_eq!(
            store.load(intent, dest).await.unwrap(),
            vec![plan("dev/x/forest/terraform@1", &bytes)]
        );
    }

    #[tokio::test]
    async fn a_plan_that_changes_nothing_is_remembered_as_such() {
        let store = store().await;
        let (intent, dest) = (Uuid::now_v7(), Uuid::now_v7());
        let no_op = SavedPlan {
            has_changes: false,
            ..plan("a", b"1")
        };

        store
            .save(intent, dest, std::slice::from_ref(&no_op))
            .await
            .unwrap();

        assert_eq!(store.load(intent, dest).await.unwrap(), vec![no_op]);
    }

    #[tokio::test]
    async fn only_the_matching_plan_step_can_replace_the_release_display() -> anyhow::Result<()> {
        let store = store().await;
        let (step, dest, artifact, project) = (
            Uuid::now_v7(),
            Uuid::now_v7(),
            Uuid::now_v7(),
            Uuid::now_v7(),
        );
        let intent: Uuid = sqlx::query_scalar(
            "WITH a AS (
                INSERT INTO annotations(slug,artifact_id,metadata,source,context,project_id,ref)
                VALUES($1,$2,'{}','{}','{}',$3,'{}') RETURNING id
             ), i AS (
                INSERT INTO release_intents(annotation_id,artifact,project_id)
                SELECT id,$2,$3 FROM a RETURNING id
             )
             INSERT INTO release_states(release_id,release_intent_id,project_id,destination_id,artifact_id,status,mode,stage_id)
             SELECT $4,id,$3,$5,$2,'RUNNING','plan','plan-hubspot' FROM i RETURNING release_intent_id",
        )
        .bind(step.to_string()).bind(artifact).bind(project).bind(step).bind(dest)
        .fetch_one(&store.db).await?;
        let report = |step, summary: &str| ReleasePlan {
            step,
            excerpt: Some((summary.into(), "redacted".into())),
        };
        store
            .save_fenced(
                intent,
                dest,
                &[plan(".", b"saved")],
                None,
                Some(report(step, "counts")),
            )
            .await?;
        let mut tx = store.db.begin().await?;
        record_release_plan(&mut tx, intent, dest, &report(Uuid::now_v7(), "other")).await?;
        let metadata: serde_json::Value =
            sqlx::query_scalar("SELECT metadata FROM annotations WHERE artifact_id = $1")
                .bind(artifact)
                .fetch_one(&mut *tx)
                .await?;
        assert_eq!(metadata["forest_pr_plan_state"], format!("release:{step}"));
        assert_eq!(metadata["forest_pr_plan_summary"], "counts");
        assert_eq!(metadata["forest_pr_plan_diff"], "redacted");
        tx.rollback().await?;
        store
            .save_fenced(
                intent,
                dest,
                &[plan(".", b"new")],
                None,
                Some(ReleasePlan {
                    step,
                    excerpt: None,
                }),
            )
            .await?;
        assert_eq!(store.load(intent, dest).await?[0].plan, b"new");
        let metadata: serde_json::Value =
            sqlx::query_scalar("SELECT metadata FROM annotations WHERE artifact_id = $1")
                .bind(artifact)
                .fetch_one(&store.db)
                .await?;
        assert_eq!(metadata, serde_json::json!({}));
        Ok(())
    }

    #[tokio::test]
    async fn saving_again_replaces_every_root_not_just_matching_ones() {
        let store = store().await;
        let (intent, dest) = (Uuid::now_v7(), Uuid::now_v7());

        store
            .save(intent, dest, &[plan("a", b"1"), plan("b", b"1")])
            .await
            .unwrap();
        store.save(intent, dest, &[plan("a", b"2")]).await.unwrap();

        assert_eq!(
            store.load(intent, dest).await.unwrap(),
            vec![plan("a", b"2")]
        );
    }

    #[tokio::test]
    async fn plans_are_scoped_to_their_intent_and_destination() {
        let store = store().await;
        let (intent, dest, other) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());

        store.save(intent, dest, &[plan("a", b"1")]).await.unwrap();

        assert!(store.load(intent, other).await.unwrap().is_empty());
        assert!(store.load(other, dest).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn discard_removes_them() {
        let store = store().await;
        let (intent, dest) = (Uuid::now_v7(), Uuid::now_v7());

        store.save(intent, dest, &[plan("a", b"1")]).await.unwrap();
        store.discard(intent, dest).await.unwrap();

        assert!(store.load(intent, dest).await.unwrap().is_empty());
    }

    #[test]
    fn only_a_plan_stage_marked_destroy_is_a_destroy_plan() {
        let stages = serde_json::json!({
            "plan-dev":    {"type": "plan", "depends_on": [], "environment": "dev"},
            "destroy-dev": {"type": "plan", "depends_on": [], "environment": "dev", "destroy": true},
            "deploy-dev":  {"type": "deploy", "depends_on": ["destroy-dev"], "environment": "dev"},
        });
        assert!(stage_is_destroy(&stages, "destroy-dev").unwrap());
        assert!(!stage_is_destroy(&stages, "plan-dev").unwrap());
        assert!(!stage_is_destroy(&stages, "deploy-dev").unwrap());
        assert!(!stage_is_destroy(&stages, "no-such-stage").unwrap());
    }

    #[tokio::test]
    async fn a_release_that_does_not_exist_is_not_a_destroy() {
        let store = store().await;
        assert!(!store.is_destroy_plan(Uuid::now_v7()).await.unwrap());
    }

    #[tokio::test]
    async fn no_plan_stage_is_recorded_for_an_unknown_intent() {
        let store = store().await;
        assert!(
            !store
                .plan_stage_ran(Uuid::now_v7(), Uuid::now_v7())
                .await
                .unwrap()
        );
    }
}
