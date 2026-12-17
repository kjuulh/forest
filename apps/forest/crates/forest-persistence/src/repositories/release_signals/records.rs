/// What a release path reported about one destination: the signal a gate waits on.
#[derive(Debug)]
pub struct SignalRecord {
    pub name: String,
    pub status: String,
    pub detail: String,
    pub destination_name: String,
    pub environment: String,
    pub reported_by: String,
    pub observed_at: chrono::DateTime<chrono::Utc>,
}
