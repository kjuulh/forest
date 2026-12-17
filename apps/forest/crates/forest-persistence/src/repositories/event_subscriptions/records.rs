use chrono::{DateTime, Utc};
use uuid::Uuid;

pub struct SubscriptionRecord {
    pub id: Uuid,
    pub organisation: String,
    pub name: String,
    pub resource_types: Vec<String>,
    pub actions: Vec<String>,
    pub projects: Vec<String>,
    pub status: String,
    pub cursor: i64,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

pub struct CreateSubscriptionParams {
    pub organisation: String,
    pub name: String,
    pub resource_types: Vec<String>,
    pub actions: Vec<String>,
    pub projects: Vec<String>,
    pub created_by_app_id: Option<Uuid>,
    pub created_by_user_id: Option<Uuid>,
    pub from_latest: bool,
}

pub struct UpdateSubscriptionParams {
    pub status: Option<String>,
    pub update_filters: bool,
    pub resource_types: Vec<String>,
    pub actions: Vec<String>,
    pub projects: Vec<String>,
}
