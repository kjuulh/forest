use std::sync::Arc;

use async_trait::async_trait;
use sqlx::PgPool;

use forest_domain::identity::Actor;

#[async_trait]
pub trait ActorLabelReads: Send + Sync {
    /// How an actor is named in a stored row: the username when there is one, otherwise the id.
    async fn actor_label(&self, actor: &Actor) -> String;
}

/// The one copy of the actor-label SQL. `grpc/secrets.rs::actor_label` delegates here, so the
/// `users.username` lookup and its fallbacks do not drift apart.
#[derive(Clone)]
pub struct ActorLabels(Arc<dyn ActorLabelReads>);

impl ActorLabels {
    pub fn new(reads: impl ActorLabelReads + 'static) -> Self {
        Self(Arc::new(reads))
    }

    pub async fn label(&self, actor: &Actor) -> String {
        self.0.actor_label(actor).await
    }
}

pub struct PgActorLabels(PgPool);

impl PgActorLabels {
    pub fn new(pool: PgPool) -> Self {
        Self(pool)
    }
}

#[async_trait]
impl ActorLabelReads for PgActorLabels {
    async fn actor_label(&self, actor: &Actor) -> String {
        match actor {
            Actor::User { user_id } => {
                sqlx::query_scalar!("SELECT username FROM users WHERE id = $1", user_id)
                    .fetch_optional(&self.0)
                    .await
                    .ok()
                    .flatten()
                    .unwrap_or_else(|| format!("user:{user_id}"))
            }
            Actor::App { app_id, .. } => format!("app:{app_id}"),
            Actor::ServiceAccount { .. } => "service-account".to_string(),
        }
    }
}
