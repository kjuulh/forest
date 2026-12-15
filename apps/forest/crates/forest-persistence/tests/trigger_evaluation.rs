//! The read the annotation path takes, against real rows: a stored pattern that does not compile is
//! skipped and reported, and the report is the warning the store has always logged.
//!
//! Skipped when `DATABASE_URL` is unset, like the projection parity test.

use std::io;
use std::sync::{Arc, Mutex};

use forest_domain::triggers::AnnotationMatchData;
use forest_persistence::repositories::triggers::{PgTriggers, Triggers};
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

/// Captures what the store logs, so the warning is asserted rather than assumed.
#[derive(Clone, Default)]
struct Capture(Arc<Mutex<Vec<u8>>>);

impl Capture {
    fn logged(&self) -> String {
        String::from_utf8(self.0.lock().expect("log buffer").clone()).expect("utf-8 log")
    }
}

impl io::Write for Capture {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.lock().expect("log buffer").extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Capture {
    type Writer = Capture;

    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

async fn pool() -> Option<PgPool> {
    let url = std::env::var("DATABASE_URL").ok()?;
    Some(
        PgPool::connect(&url)
            .await
            .expect("connect to the trigger evaluation database"),
    )
}

async fn seed_project(tx: &mut Transaction<'_, Postgres>) -> (Uuid, String) {
    let project_id = Uuid::now_v7();
    let organisation = format!("trigger-eval-{}", Uuid::now_v7());
    sqlx::query("INSERT INTO organisations (id, name) VALUES ($1, $2)")
        .bind(Uuid::now_v7())
        .bind(&organisation)
        .execute(&mut **tx)
        .await
        .expect("insert organisation");
    sqlx::query("INSERT INTO projects (id, organisation, project) VALUES ($1, $2, 'eval')")
        .bind(project_id)
        .bind(&organisation)
        .execute(&mut **tx)
        .await
        .expect("insert project");
    (project_id, organisation)
}

/// A trigger row as a hand-edited or pre-validation row can be: the API refuses an invalid pattern,
/// so this is the only way one reaches the projection.
async fn insert_trigger(
    tx: &mut Transaction<'_, Postgres>,
    project_id: Uuid,
    name: &str,
    branch_pattern: Option<&str>,
) {
    sqlx::query(
        "INSERT INTO triggers (id, project_id, name, branch_pattern, target_environments)
         VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(Uuid::now_v7())
    .bind(project_id)
    .bind(name)
    .bind(branch_pattern)
    .bind(vec!["production".to_owned()])
    .execute(&mut **tx)
    .await
    .expect("insert trigger");
}

#[tokio::test]
async fn a_stored_pattern_that_does_not_compile_is_skipped_and_reported() {
    let Some(pool) = pool().await else {
        eprintln!("skipping: DATABASE_URL is not set");
        return;
    };

    let capture = Capture::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(capture.clone())
        .with_ansi(false)
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);

    let mut tx = pool.begin().await.expect("begin");
    let (project_id, organisation) = seed_project(&mut tx).await;
    insert_trigger(&mut tx, project_id, "good", Some("^main$")).await;
    insert_trigger(&mut tx, project_id, "broken", Some("[invalid")).await;
    tx.commit().await.expect("commit the seed");

    let triggers = Triggers::new(PgTriggers::new(pool.clone()));
    let data = AnnotationMatchData {
        branch: Some("main".into()),
        title: "x".into(),
        author: None,
        commit_message: None,
        source_type: None,
    };
    let matches = triggers
        .evaluate(&project_id, &data)
        .await
        .expect("evaluate triggers");

    assert_eq!(
        matches.len(),
        1,
        "only the row whose patterns compile matches"
    );
    assert_eq!(matches[0].trigger_name, "good");

    let logged = capture.logged();
    assert!(
        logged.contains("invalid regex in trigger"),
        "the warning is logged again: {logged}"
    );
    assert!(
        logged.contains("[invalid"),
        "the warning names the pattern: {logged}"
    );

    sqlx::query("DELETE FROM projects WHERE id = $1")
        .bind(project_id)
        .execute(&pool)
        .await
        .expect("delete the seeded project");
    sqlx::query("DELETE FROM organisations WHERE name = $1")
        .bind(&organisation)
        .execute(&pool)
        .await
        .expect("delete the seeded organisation");
}
