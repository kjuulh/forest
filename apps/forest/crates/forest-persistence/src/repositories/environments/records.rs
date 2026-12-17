use uuid::Uuid;

pub struct EnvironmentRecord {
    pub id: Uuid,
    pub organisation: String,
    pub name: String,
    pub description: Option<String>,
    pub sort_order: i32,
    pub created_at: chrono::DateTime<chrono::Utc>,
}

pub enum EnvironmentLookup {
    Id(Uuid),
    Name { organisation: String, name: String },
}
