use std::{collections::HashMap, sync::Arc, time::Duration};

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{DateTime, Utc};
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use uuid::Uuid;

use crate::{
    State,
    domains::release_intent_display::IntentKey,
    infrastructure::runtime::release_intent_projection::NAME as PROJECTION_NAME,
    observability::projection_freshness::ProjectionRegistry,
    persistence::projections::release_intent_lookup,
    persistence::repositories::release_intents::{Intent, ReleaseIntents},
    queries::release_intent_display::{
        PolicyBlockerCache, ReleaseIntentDisplay, ReleaseIntentDisplayState,
        intent_to_stage_states, plan_wait, release_policy_blocker, show_plan_wait,
    },
    services::{
        release_event_store::ReleaseIntentRow,
        release_registry::{Project, ReleaseAnnotation},
    },
};

#[derive(Debug, thiserror::Error)]
pub(crate) enum ReadError {
    #[error("release intent not found")]
    NotFound,
    #[error("more than one release intent matches this prefix; use a full intent UUID")]
    Ambiguous,
    #[error("invalid or mismatched page token")]
    BadToken,
    #[error("release intent detail exceeds the supported response size")]
    TooLarge,
    #[error(transparent)]
    Sql(#[from] sqlx::Error),
    #[error(transparent)]
    InvalidStoredAnnotation(#[from] serde_json::Error),
}

pub(crate) struct Scope {
    pub(crate) org_id: Uuid,
    pub(crate) organisation: String,
    pub(crate) project: Option<Uuid>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub(crate) struct Seek {
    pub(crate) at: DateTime<Utc>,
    pub(crate) id: Uuid,
}

#[derive(Debug)]
pub(crate) enum IntentIdentifier {
    Exact(Uuid),
    Prefix { from: Uuid, until: Option<Uuid> },
}

impl IntentIdentifier {
    pub(crate) fn prefix(prefix: &str) -> Option<Self> {
        if !(8..32).contains(&prefix.len()) || !prefix.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let bits = 4 * (32 - prefix.len());
        let from = u128::from_str_radix(prefix, 16).ok()? << bits;
        Some(Self::Prefix {
            from: Uuid::from_u128(from),
            until: from.checked_add(1 << bits).map(Uuid::from_u128),
        })
    }
}

#[derive(Serialize, Deserialize)]
enum Cursor {
    Intents {
        project: Option<Uuid>,
        artifact: Option<Uuid>,
        after: Seek,
    },
    Stages {
        intent: Uuid,
        after: String,
    },
    Steps {
        intent: Uuid,
        after: Seek,
    },
}

pub(crate) enum DetailPage<'a> {
    First,
    Stage(&'a str),
    Step(&'a str),
}

pub(crate) struct IntentDetail {
    pub(crate) intent: Intent,
    pub(crate) annotation: Option<forest_grpc_interface::Artifact>,
    pub(crate) stages: Vec<forest_grpc_interface::PipelineStageState>,
    pub(crate) steps: Vec<forest_grpc_interface::ReleaseStepState>,
    pub(crate) next_stage: String,
    pub(crate) next_step: String,
}

#[derive(Clone)]
pub(crate) struct ReleaseIntentQuery {
    pub(crate) repo: ReleaseIntents,
    display: ReleaseIntentDisplay,
    key: Arc<[u8; 32]>,
    projections: ProjectionRegistry,
}

pub(crate) trait ReleaseIntentQueryState {
    fn release_intent_query(&self) -> ReleaseIntentQuery;
}

impl ReleaseIntentQueryState for State {
    fn release_intent_query(&self) -> ReleaseIntentQuery {
        let mut key = Hmac::<Sha256>::new_from_slice(&self.config.access_token_secret_key)
            .expect("HMAC accepts any key length");
        key.update(b"forest release intent page token signing key v1");
        let options = self.db.connect_options().as_ref().clone().options([
            ("statement_timeout", "3000"),
            ("default_transaction_read_only", "on"),
        ]);
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(4)
            .acquire_timeout(Duration::from_secs(1))
            .connect_lazy_with(options);
        ReleaseIntentQuery {
            repo: ReleaseIntents(pool),
            display: self.release_intent_display(),
            key: Arc::new(key.finalize().into_bytes().into()),
            projections: self.projections.clone(),
        }
    }
}

impl ReleaseIntentQuery {
    pub(crate) async fn list(
        &self,
        scope: &Scope,
        artifact: Option<Uuid>,
        page_size: usize,
        token: &str,
    ) -> Result<(Vec<Intent>, String), ReadError> {
        let after = if token.is_empty() {
            None
        } else {
            match self.verify(scope.org_id, token)? {
                Cursor::Intents {
                    project,
                    artifact: filter,
                    after,
                } if project == scope.project && filter == artifact => Some(after),
                _ => return Err(ReadError::BadToken),
            }
        };
        let mut intents = self
            .repo
            .list(scope, artifact, after, page_size + 1)
            .await?;
        let mut next = String::new();
        if intents.len() > page_size {
            intents.pop();
            let last = &intents[page_size - 1];
            next = self.sign(
                scope.org_id,
                Cursor::Intents {
                    project: scope.project,
                    artifact,
                    after: Seek {
                        at: last.created,
                        id: last.id,
                    },
                },
            );
        }
        if let Some(first) = intents.first() {
            self.shadow(scope, first);
        }
        Ok((intents, next))
    }

    pub(crate) async fn get(
        &self,
        scope: &Scope,
        identifier: IntentIdentifier,
        page: DetailPage<'_>,
    ) -> Result<IntentDetail, ReadError> {
        const PAGE: usize = 50;
        let mut found = self.repo.lookup(scope, identifier).await?;
        if found.len() > 1 {
            return Err(ReadError::Ambiguous);
        }
        let intent = found.pop().ok_or(ReadError::NotFound)?;
        let stage_after = match page {
            DetailPage::Stage(token) => match self.verify(scope.org_id, token)? {
                Cursor::Stages { intent: id, after } if id == intent.id => Some(after),
                _ => return Err(ReadError::BadToken),
            },
            _ => None,
        };
        let step_after = match page {
            DetailPage::Step(token) => match self.verify(scope.org_id, token)? {
                Cursor::Steps { intent: id, after } if id == intent.id => Some(after),
                _ => return Err(ReadError::BadToken),
            },
            _ => None,
        };

        let mut cache = PolicyBlockerCache::new();
        let mut stages = Vec::new();
        let mut next_stage = String::new();
        if !matches!(page, DetailPage::Step(_)) {
            let source = self.repo.source(&intent).await?;
            if source.too_large {
                return Err(ReadError::TooLarge);
            }
            stages = intent_to_stage_states(
                &self.display,
                &ReleaseIntentRow {
                    release_intent_id: intent.id,
                    artifact_id: intent.artifact_id,
                    project: intent.project.clone(),
                    created_at: intent.created,
                    stages: source.stages,
                    stage_states: source.stage_states,
                },
                &mut cache,
            )
            .await;
            if let Some(after) = stage_after {
                stages.retain(|stage| stage.stage_id > after);
            }
            stages.sort_unstable_by(|a, b| a.stage_id.cmp(&b.stage_id));
            if stages.len() > PAGE {
                stages.truncate(PAGE);
                next_stage = self.sign(
                    scope.org_id,
                    Cursor::Stages {
                        intent: intent.id,
                        after: stages[PAGE - 1].stage_id.clone(),
                    },
                );
            }
        }

        let mut steps = Vec::new();
        let mut next_step = String::new();
        if !matches!(page, DetailPage::Stage(_)) {
            let mut rows = self
                .repo
                .steps(&intent, &scope.organisation, step_after, PAGE + 1)
                .await?;
            if rows.len() > PAGE {
                rows.pop();
                let last = &rows[PAGE - 1];
                next_step = self.sign(
                    scope.org_id,
                    Cursor::Steps {
                        intent: intent.id,
                        after: Seek {
                            at: last.queued_at,
                            id: last.release_id,
                        },
                    },
                );
            }
            let mut requeues = self
                .requeues(rows.iter().map(|row| row.release_id).collect())
                .await?;
            for row in rows {
                let error_message = if row.status == "QUEUED" {
                    match release_policy_blocker(
                        &self.display,
                        &intent.id,
                        &row.environment,
                        &mut cache,
                    )
                    .await
                    {
                        Some(reason) => Some(reason),
                        None => {
                            let wait = plan_wait(&self.display, &row.release_id).await;
                            if let Some(reason) = &wait {
                                show_plan_wait(&mut stages, row.stage_id.as_deref(), reason);
                            }
                            wait
                        }
                    }
                } else {
                    row.error_message
                };
                let interruptions = requeues.remove(&row.release_id).unwrap_or_default();
                steps.push(forest_grpc_interface::ReleaseStepState {
                    release_id: row.release_id.to_string(),
                    stage_id: row.stage_id,
                    destination_name: row.destination_name,
                    environment: row.environment,
                    status: row.status,
                    queued_at: Some(row.queued_at.to_rfc3339()),
                    assigned_at: row.assigned_at.map(|at| at.to_rfc3339()),
                    started_at: row.started_at.map(|at| at.to_rfc3339()),
                    completed_at: row.completed_at.map(|at| at.to_rfc3339()),
                    error_message,
                    attempt: (!interruptions.is_empty()).then_some(interruptions.len() as i32 + 1),
                    interruptions,
                });
            }
        }

        let annotation = if matches!(page, DetailPage::First) {
            self.repo
                .annotation(&intent)
                .await?
                .map(|row| {
                    Ok::<_, serde_json::Error>(
                        ReleaseAnnotation {
                            id: intent.annotation_id,
                            artifact_id: intent.artifact_id,
                            slug: row.slug,
                            metadata: serde_json::from_value(row.metadata)?,
                            source: serde_json::from_value(row.source)?,
                            context: serde_json::from_value(row.context)?,
                            reference: serde_json::from_value(row.reference)?,
                            project: Project {
                                organisation: scope.organisation.clone(),
                                project: intent.project.clone(),
                            },
                            destinations: Vec::new(),
                            created_at: row.created,
                        }
                        .into(),
                    )
                })
                .transpose()?
        } else {
            None
        };
        if matches!(page, DetailPage::First) && intent.slug.is_some() && annotation.is_none() {
            return Err(ReadError::TooLarge);
        }
        if matches!(page, DetailPage::First) {
            self.shadow(scope, &intent);
        }
        Ok(IntentDetail {
            intent,
            annotation,
            stages,
            steps,
            next_stage,
            next_step,
        })
    }

    fn shadow(&self, scope: &Scope, intent: &Intent) {
        let Some((generation, permit)) = self.projections.shadow(PROJECTION_NAME) else {
            return;
        };
        let projections = self.projections.clone();
        let pool = self.repo.0.clone();
        let key = IntentKey {
            intent_id: intent.id,
            org_id: scope.org_id,
            project_id: intent.project_id,
        };
        tokio::spawn(async move {
            let _permit = permit;
            match tokio::time::timeout(
                Duration::from_millis(200),
                release_intent_lookup::compare(&pool, generation, key),
            )
            .await
            {
                Ok(Ok(Some(matches))) => {
                    projections.parity(PROJECTION_NAME, generation, matches);
                    if !matches {
                        tracing::warn!(
                            generation,
                            "release projection differs at a matching source version"
                        );
                    }
                }
                Ok(Ok(None)) => tracing::trace!(
                    generation,
                    "release projection parity sample not comparable"
                ),
                Ok(Err(error)) => {
                    tracing::warn!(generation, %error, "release projection parity sample failed")
                }
                Err(_) => tracing::debug!(generation, "release projection parity sample timed out"),
            }
        });
    }

    async fn requeues(&self, releases: Vec<Uuid>) -> Result<HashMap<Uuid, Vec<String>>, ReadError> {
        const MAX_REQUEUES: usize = 16;
        let mut result = HashMap::<_, Vec<_>>::new();
        if !releases.is_empty() {
            for (id, reason) in self.repo.requeues(&releases, MAX_REQUEUES + 1).await? {
                let entries = result.entry(id).or_default();
                if entries.len() == MAX_REQUEUES {
                    return Err(ReadError::TooLarge);
                }
                entries.push(reason);
            }
        }
        Ok(result)
    }

    fn mac(&self, org_id: Uuid, bytes: &[u8]) -> Hmac<Sha256> {
        let mut mac = Hmac::<Sha256>::new_from_slice(self.key.as_slice()).expect("fixed HMAC key");
        mac.update(org_id.as_bytes());
        mac.update(bytes);
        mac
    }

    fn sign(&self, org_id: Uuid, cursor: Cursor) -> String {
        let mut bytes = vec![1];
        serde_json::to_writer(&mut bytes, &cursor).expect("cursor fields serialize");
        bytes.extend(self.mac(org_id, &bytes).finalize().into_bytes());
        URL_SAFE_NO_PAD.encode(bytes)
    }

    fn verify(&self, org_id: Uuid, token: &str) -> Result<Cursor, ReadError> {
        let bytes = URL_SAFE_NO_PAD
            .decode(token)
            .map_err(|_| ReadError::BadToken)?;
        let (body, tag) = bytes
            .split_at_checked(bytes.len().saturating_sub(32))
            .ok_or(ReadError::BadToken)?;
        self.mac(org_id, body)
            .verify_slice(tag)
            .map_err(|_| ReadError::BadToken)?;
        let Some((&1, body)) = body.split_first() else {
            return Err(ReadError::BadToken);
        };
        serde_json::from_slice(body).map_err(|_| ReadError::BadToken)
    }
}
