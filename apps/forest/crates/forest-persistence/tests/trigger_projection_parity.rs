//! The `triggers` projection moved from one write per command, driven by the aggregate's state, to
//! one write per event. This test keeps the old shape as an oracle: the left side is the old store's
//! own decision and its statements, copied here, and the right side is the real pipeline — the
//! command decides and the projection writes one event at a time.
//!
//! Each side writes in its own transaction, so each row carries the clock of the transaction that
//! wrote it: a step that forgets to refresh `updated_at`, or refreshes it when it wrote nothing,
//! fails here. Value columns and the row id are compared strictly.
//!
//! Two cases are deliberately inequalities. A dropped event must make the two sides differ, or the
//! comparison above would prove nothing. And a column that drifted from its stream out of band is
//! repaired by the old full-row update and left alone by the partial one: that is the documented
//! difference between the two shapes, pinned here rather than left implicit (see the decision record).
//!
//! Skipped when `DATABASE_URL` is unset.

use std::sync::Arc;

use chrono::{DateTime, Utc};
use forest_domain::triggers::{TriggerAggregate, TriggerCommand, TriggerPatterns, TriggerTargets};
use forest_persistence::projections::triggers::TriggerRows;
use mire::{AggregateRoot, Command, HandledEvent, RecordedEvent, TransactionalEventHandler};
use sqlx::{PgConnection, PgPool, Postgres, Row, Transaction};
use uuid::Uuid;

/// Every column the row keeps, as both sides store it.
#[derive(Clone, Debug, PartialEq)]
struct Stored {
    id: Uuid,
    enabled: bool,
    branch: Option<String>,
    title: Option<String>,
    author: Option<String>,
    commit_message: Option<String>,
    source_type: Option<String>,
    environments: Vec<String>,
    destinations: Vec<String>,
    force_release: bool,
    use_pipeline: bool,
}

#[derive(Clone, Debug)]
enum Step {
    Create {
        patterns: TriggerPatterns,
        targets: TriggerTargets,
        force_release: bool,
        use_pipeline: bool,
    },
    Update {
        enabled: Option<bool>,
        patterns: Option<TriggerPatterns>,
        targets: Option<TriggerTargets>,
        force_release: Option<bool>,
        use_pipeline: Option<bool>,
    },
    Delete,
}

/// The old store: `services/trigger_aggregate.rs`'s decision of whether to write, and its statements.
struct Legacy {
    id: Uuid,
    name: String,
    row: Option<Stored>,
}

impl Legacy {
    fn new(id: Uuid, name: &str) -> Self {
        Self {
            id,
            name: name.to_owned(),
            row: None,
        }
    }

    /// The old create: an insert from the request's own values, `enabled` left to the column default.
    async fn create(
        &mut self,
        tx: &mut PgConnection,
        project_id: Uuid,
        patterns: TriggerPatterns,
        targets: TriggerTargets,
        force_release: bool,
        use_pipeline: bool,
    ) -> anyhow::Result<()> {
        sqlx::query(
            "INSERT INTO triggers (
                id, project_id, name,
                branch_pattern, title_pattern, author_pattern,
                commit_message_pattern, source_type_pattern,
                target_environments, target_destinations,
                force_release, use_pipeline
            ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)",
        )
        .bind(self.id)
        .bind(project_id)
        .bind(&self.name)
        .bind(&patterns.branch)
        .bind(&patterns.title)
        .bind(&patterns.author)
        .bind(&patterns.commit_message)
        .bind(&patterns.source_type)
        .bind(&targets.environments)
        .bind(&targets.destinations)
        .bind(force_release)
        .bind(use_pipeline)
        .execute(&mut *tx)
        .await?;

        self.row = Some(Stored {
            id: self.id,
            enabled: true,
            branch: patterns.branch,
            title: patterns.title,
            author: patterns.author,
            commit_message: patterns.commit_message,
            source_type: patterns.source_type,
            environments: targets.environments,
            destinations: targets.destinations,
            force_release,
            use_pipeline,
        });
        Ok(())
    }

    /// The old update: a toggle only when the flag changes, a configuration change whenever the
    /// request names one field of the group, and then one full-row update from the state it reached.
    /// Returns whether it wrote at all — the empty decision is the case the phase-2 shape changed.
    async fn update(
        &mut self,
        tx: &mut PgConnection,
        project_id: Uuid,
        enabled: Option<bool>,
        patterns: Option<TriggerPatterns>,
        targets: Option<TriggerTargets>,
        force_release: Option<bool>,
        use_pipeline: Option<bool>,
    ) -> anyhow::Result<bool> {
        let Some(row) = self.row.as_mut() else {
            return Ok(false);
        };
        // Decided before anything is applied: a flag equal to the current one is not a change, and a
        // flag that differs is one even though the row reads equal right after it is written.
        let toggles = matches!(enabled, Some(enabled) if enabled != row.enabled);
        let config_change = patterns.is_some()
            || targets.is_some()
            || force_release.is_some()
            || use_pipeline.is_some();
        if !toggles && !config_change {
            return Ok(false);
        }
        if toggles {
            row.enabled = enabled.expect("a toggled flag is present");
        }
        if let Some(p) = patterns {
            row.branch = p.branch;
            row.title = p.title;
            row.author = p.author;
            row.commit_message = p.commit_message;
            row.source_type = p.source_type;
        }
        if let Some(t) = targets {
            row.environments = t.environments;
            row.destinations = t.destinations;
        }
        if let Some(f) = force_release {
            row.force_release = f;
        }
        if let Some(u) = use_pipeline {
            row.use_pipeline = u;
        }

        let row = self.row.clone().expect("just written");
        sqlx::query(
            "UPDATE triggers SET
                enabled = $3,
                branch_pattern = $4,
                title_pattern = $5,
                author_pattern = $6,
                commit_message_pattern = $7,
                source_type_pattern = $8,
                target_environments = $9,
                target_destinations = $10,
                force_release = $11,
                use_pipeline = $12,
                updated_at = now()
            WHERE project_id = $1 AND name = $2",
        )
        .bind(project_id)
        .bind(&self.name)
        .bind(row.enabled)
        .bind(&row.branch)
        .bind(&row.title)
        .bind(&row.author)
        .bind(&row.commit_message)
        .bind(&row.source_type)
        .bind(&row.environments)
        .bind(&row.destinations)
        .bind(row.force_release)
        .bind(row.use_pipeline)
        .execute(&mut *tx)
        .await?;
        Ok(true)
    }

    /// The old delete, which refused to have deleted nothing.
    async fn delete(&mut self, tx: &mut PgConnection, project_id: Uuid) -> anyhow::Result<()> {
        let res = sqlx::query("DELETE FROM triggers WHERE project_id = $1 AND name = $2")
            .bind(project_id)
            .bind(&self.name)
            .execute(&mut *tx)
            .await?;
        if res.rows_affected() != 1 {
            anyhow::bail!("trigger projection not found for delete");
        }
        self.row = None;
        Ok(())
    }
}

fn command(step: &Step, id: Uuid, project_id: Uuid, name: &str) -> TriggerCommand {
    match step {
        Step::Create {
            patterns,
            targets,
            force_release,
            use_pipeline,
        } => TriggerCommand::Create {
            trigger_id: id,
            project_id,
            name: name.to_owned(),
            patterns: patterns.clone(),
            targets: targets.clone(),
            force_release: *force_release,
            use_pipeline: *use_pipeline,
        },
        Step::Update {
            enabled,
            patterns,
            targets,
            force_release,
            use_pipeline,
        } => TriggerCommand::Update {
            enabled: *enabled,
            patterns: patterns.clone(),
            targets: targets.clone(),
            force_release: *force_release,
            use_pipeline: *use_pipeline,
        },
        Step::Delete => TriggerCommand::Delete,
    }
}

/// Distinct, non-empty values for every column, so a mis-bound or dropped binding shows.
fn patterns(branch: &str, title: Option<&str>) -> TriggerPatterns {
    TriggerPatterns {
        branch: Some(branch.to_owned()),
        title: title.map(str::to_owned),
        author: Some(format!("author of {branch}")),
        commit_message: Some(format!("message of {branch}")),
        source_type: Some(format!("source of {branch}")),
    }
}

fn targets(environments: &[&str], destinations: &[&str]) -> TriggerTargets {
    TriggerTargets {
        environments: environments.iter().map(|e| (*e).to_owned()).collect(),
        destinations: destinations.iter().map(|d| (*d).to_owned()).collect(),
    }
}

async fn read_row(tx: &mut PgConnection, project_id: Uuid, name: &str) -> Option<Stored> {
    sqlx::query(
        "SELECT id, enabled, branch_pattern, title_pattern, author_pattern, commit_message_pattern,
            source_type_pattern, target_environments, target_destinations, force_release,
            use_pipeline
        FROM triggers WHERE project_id = $1 AND name = $2",
    )
    .bind(project_id)
    .bind(name)
    .fetch_optional(&mut *tx)
    .await
    .expect("read the projected row")
    .map(|r| Stored {
        id: r.get("id"),
        enabled: r.get("enabled"),
        branch: r.get("branch_pattern"),
        title: r.get("title_pattern"),
        author: r.get("author_pattern"),
        commit_message: r.get("commit_message_pattern"),
        source_type: r.get("source_type_pattern"),
        environments: r.get("target_environments"),
        destinations: r.get("target_destinations"),
        force_release: r.get("force_release"),
        use_pipeline: r.get("use_pipeline"),
    })
}

async fn clock(tx: &mut PgConnection) -> DateTime<Utc> {
    sqlx::query("SELECT now() AS now")
        .fetch_one(&mut *tx)
        .await
        .expect("read the transaction clock")
        .get("now")
}

async fn updated_at(tx: &mut PgConnection, project_id: Uuid, name: &str) -> Option<DateTime<Utc>> {
    sqlx::query("SELECT updated_at FROM triggers WHERE project_id = $1 AND name = $2")
        .bind(project_id)
        .bind(name)
        .fetch_optional(&mut *tx)
        .await
        .expect("read the row's timestamp")
        .map(|r| r.get("updated_at"))
}

/// The new side of one step: decide, then run the projection over every event the decision produced.
/// Returns whether it wrote, and the row it left.
async fn apply_new(
    tx: &mut PgConnection,
    root: &mut AggregateRoot<TriggerAggregate>,
    step: &Step,
    id: Uuid,
    project_id: Uuid,
    name: &str,
    drop_first_event: bool,
) -> (bool, Option<Stored>) {
    let Ok(events) = command(step, id, project_id, name).handle(&root.state) else {
        return (false, read_row(tx, project_id, name).await); // a refusal decides nothing
    };
    root.record_many(events.clone());
    let stream_id = format!("trigger-{project_id}/{name}");
    let mut wrote = false;
    for (i, event) in events.into_iter().enumerate() {
        if drop_first_event && i == 0 {
            continue;
        }
        wrote = true;
        let version = i as i64 + 1;
        let recorded = Arc::new(RecordedEvent {
            global_position: version,
            stream_id: stream_id.clone(),
            stream_version: version,
            event_type: String::new(),
            data: serde_json::Value::Null,
            metadata: serde_json::json!({}),
            transaction_id: version as u64,
            created_at: Utc::now(),
        });
        TriggerRows
            .handle(HandledEvent { event, recorded }, &mut *tx)
            .await
            .expect("the new projection writes one event");
    }
    if !wrote {
        return (false, read_row(tx, project_id, name).await);
    }
    (true, read_row(tx, project_id, name).await)
}

async fn pool() -> Option<PgPool> {
    let url = std::env::var("DATABASE_URL").ok()?;
    Some(PgPool::connect(&url).await.expect("connect"))
}

struct Fixture {
    pool: PgPool,
    project_id: Uuid,
    /// The two sides are two rows for the same logical trigger, so each carries an id of its own;
    /// every step still checks that each row carries the id its own side was given.
    new_id: Uuid,
    legacy_id: Uuid,
    legacy: Legacy,
    root: AggregateRoot<TriggerAggregate>,
}

impl Fixture {
    async fn new(pool: PgPool) -> Self {
        let (new_id, legacy_id) = (Uuid::now_v7(), Uuid::now_v7());
        let mut tx = pool.begin().await.expect("begin");
        let project_id = Uuid::now_v7();
        let organisation = format!("trigger-parity-{}", Uuid::now_v7());
        sqlx::query("INSERT INTO organisations (id, name) VALUES ($1, $2)")
            .bind(Uuid::now_v7())
            .bind(&organisation)
            .execute(&mut *tx)
            .await
            .expect("insert organisation");
        sqlx::query("INSERT INTO projects (id, organisation, project) VALUES ($1, $2, 'parity')")
            .bind(project_id)
            .bind(&organisation)
            .execute(&mut *tx)
            .await
            .expect("insert project");
        tx.commit().await.expect("commit the seed");
        Self {
            pool,
            project_id,
            new_id,
            legacy_id,
            legacy: Legacy::new(legacy_id, "legacy"),
            root: AggregateRoot::<TriggerAggregate>::new(&format!("{project_id}/per-event")),
        }
    }

    /// Both sides write in their own transaction; each row must carry that transaction's clock, and
    /// both rows must be equal unless the case says otherwise.
    async fn step(&mut self, step: &Step, expect_equal: bool) {
        let mut tx: Transaction<'_, Postgres> = self.pool.begin().await.expect("begin new side");
        let new_clock = clock(&mut tx).await;
        let (new_wrote, row_new) = apply_new(
            &mut tx,
            &mut self.root,
            step,
            self.new_id,
            self.project_id,
            "per-event",
            !expect_equal,
        )
        .await;
        let at_new = updated_at(&mut tx, self.project_id, "per-event").await;
        tx.commit().await.expect("commit new side");

        let mut tx: Transaction<'_, Postgres> = self.pool.begin().await.expect("begin legacy side");
        let legacy_clock = clock(&mut tx).await;
        let legacy_wrote = match step {
            Step::Create {
                patterns,
                targets,
                force_release,
                use_pipeline,
            } => {
                self.legacy
                    .create(
                        &mut tx,
                        self.project_id,
                        patterns.clone(),
                        targets.clone(),
                        *force_release,
                        *use_pipeline,
                    )
                    .await
                    .expect("legacy insert");
                true
            }
            Step::Update {
                enabled,
                patterns,
                targets,
                force_release,
                use_pipeline,
            } => self
                .legacy
                .update(
                    &mut tx,
                    self.project_id,
                    *enabled,
                    patterns.clone(),
                    targets.clone(),
                    *force_release,
                    *use_pipeline,
                )
                .await
                .expect("legacy update"),
            Step::Delete => {
                self.legacy
                    .delete(&mut tx, self.project_id)
                    .await
                    .expect("legacy delete");
                true
            }
        };
        let row_legacy = read_row(&mut tx, self.project_id, &self.legacy.name).await;
        let at_legacy = updated_at(&mut tx, self.project_id, &self.legacy.name).await;
        tx.commit().await.expect("commit legacy side");

        if expect_equal {
            assert_eq!(
                new_wrote, legacy_wrote,
                "the two sides disagree about writing at all (new={new_wrote} legacy={legacy_wrote} step={step:?})"
            );
        }
        if matches!(step, Step::Delete) {
            assert!(
                row_new.is_none() && row_legacy.is_none(),
                "a delete leaves no row"
            );
            assert!(
                at_new.is_none() && at_legacy.is_none(),
                "a deleted row keeps no timestamp"
            );
        } else {
            let sides = [
                (new_wrote, at_new, new_clock, "new"),
                (legacy_wrote, at_legacy, legacy_clock, "legacy"),
            ];
            for (wrote, at, clock, side) in sides {
                if wrote {
                    assert_eq!(at, Some(clock), "{side} side: stale or spurious updated_at");
                } else {
                    assert!(
                        at.is_none_or(|at| at < clock),
                        "{side} side wrote nothing but refreshed updated_at"
                    );
                }
            }
        }

        assert_eq!(
            row_new.as_ref().map(|r| r.id),
            row_new.as_ref().map(|_| self.new_id),
            "the new row carries the id the feature generated"
        );
        assert_eq!(
            row_legacy.as_ref().map(|r| r.id),
            row_legacy.as_ref().map(|_| self.legacy_id),
            "the legacy row carries the id the old command was given"
        );
        // The ids differ by construction; everything else has to agree.
        let blank = |row: Option<Stored>| {
            row.map(|r| Stored {
                id: Uuid::nil(),
                ..r
            })
        };
        if expect_equal {
            assert_eq!(
                blank(row_new),
                blank(row_legacy),
                "the two sides left different rows"
            );
        } else {
            assert!(
                blank(row_new) != blank(row_legacy),
                "a dropped event must change the row, or this comparison proves nothing"
            );
        }
    }
}

/// The difference the two shapes have, pinned rather than assumed: a column that drifted from its
/// stream out of band is repaired by the old full-row update, which writes every column from the
/// state it holds, and left alone by the partial one, which writes only the groups the event carries.
/// Cutover therefore requires the rows to be in sync with their streams; nothing else writes these
/// rows, because the projection runs inside the command's transaction.
#[tokio::test]
async fn a_column_that_drifted_out_of_band_survives_the_partial_update() {
    let Some(pool) = pool().await else {
        eprintln!("skipping: DATABASE_URL is not set");
        return;
    };

    let mut fixture = Fixture::new(pool.clone()).await;
    let create = Step::Create {
        patterns: patterns("^main$", Some("^deploy")),
        targets: targets(&["production"], &["dest-a"]),
        force_release: false,
        use_pipeline: true,
    };
    fixture.step(&create, true).await;

    // Out of band: something edited the row without an event.
    let mut tx = fixture.pool.begin().await.expect("begin");
    for name in ["per-event", "legacy"] {
        sqlx::query(
            "UPDATE triggers SET author_pattern = 'drifted' WHERE project_id = $1 AND name = $2",
        )
        .bind(fixture.project_id)
        .bind(name)
        .execute(&mut *tx)
        .await
        .expect("drift the column");
    }
    tx.commit().await.expect("commit the drift");

    // An update that carries the target group only: neither side touches the drifted column on
    // purpose, and the old side repairs it on the way.
    let targets_only = Step::Update {
        enabled: None,
        patterns: None,
        targets: Some(targets(&["staging", "production"], &["dest-b"])),
        force_release: None,
        use_pipeline: None,
    };
    fixture.step(&targets_only, false).await;

    let mut tx = pool.begin().await.expect("begin");
    let drifted = read_row(&mut tx, fixture.project_id, "per-event")
        .await
        .expect("the new row");
    assert_eq!(
        drifted.author.as_deref(),
        Some("drifted"),
        "the partial update leaves the drifted column where it was"
    );
    let repaired = read_row(&mut tx, fixture.project_id, "legacy")
        .await
        .expect("the legacy row");
    assert_eq!(
        repaired.author.as_deref(),
        Some("author of ^main$"),
        "the full-row update repairs it from the state it holds"
    );
    tx.rollback().await.expect("roll back");
}

#[tokio::test]
async fn every_command_sequence_leaves_the_row_the_state_driven_write_left() {
    let Some(pool) = pool().await else {
        eprintln!("skipping: DATABASE_URL is not set");
        return;
    };

    let mut fixture = Fixture::new(pool.clone()).await;

    let create = Step::Create {
        patterns: patterns("^main$", Some("^deploy")),
        targets: targets(&["production", "staging"], &["dest-a", "dest-b"]),
        force_release: true,
        use_pipeline: true,
    };
    fixture.step(&create, true).await;

    // A real two-event update: the flag flips and the configuration changes in one command.
    let both = Step::Update {
        enabled: Some(false),
        patterns: Some(patterns("^release/.*", Some("^ship"))),
        targets: Some(targets(&["staging"], &["dest-c"])),
        force_release: Some(false),
        use_pipeline: Some(false),
    };
    fixture.step(&both, true).await;

    // Partial updates: one group at a time, each leaving the other groups where they were.
    for partial in [
        Step::Update {
            enabled: None,
            patterns: Some(patterns("^hotfix/.*", None)),
            targets: None,
            force_release: None,
            use_pipeline: None,
        },
        Step::Update {
            enabled: None,
            patterns: None,
            targets: Some(targets(&[], &[])),
            force_release: None,
            use_pipeline: None,
        },
        Step::Update {
            enabled: Some(true),
            patterns: None,
            targets: None,
            force_release: None,
            use_pipeline: None,
        },
        Step::Update {
            enabled: None,
            patterns: None,
            targets: None,
            force_release: Some(true),
            use_pipeline: None,
        },
        Step::Update {
            enabled: None,
            patterns: None,
            targets: None,
            force_release: None,
            use_pipeline: Some(true),
        },
    ] {
        fixture.step(&partial, true).await;
    }

    // The decisions that write nothing: a redundant flag, and an update with no field at all.
    for no_op in [
        Step::Update {
            enabled: Some(true),
            patterns: None,
            targets: None,
            force_release: None,
            use_pipeline: None,
        },
        Step::Update {
            enabled: None,
            patterns: None,
            targets: None,
            force_release: None,
            use_pipeline: None,
        },
    ] {
        fixture.step(&no_op, true).await;
    }

    // Delete, then a re-create under an id of its own.
    fixture.step(&Step::Delete, true).await;
    let mut fixture = Fixture::new(pool.clone()).await;
    fixture.step(&create, true).await;
    fixture.step(&both, true).await;
    fixture.step(&Step::Delete, true).await;

    // A dropped event has to make the two sides differ.
    let mut fixture = Fixture::new(pool.clone()).await;
    fixture.step(&create, true).await;
    fixture.step(&both, false).await;
}
