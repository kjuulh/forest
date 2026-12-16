use chrono::{DateTime, Utc};

#[cfg(test)]
mod tests;

/// One stage's run against a destination. A log block records its destination, not its run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StageRun<'a> {
    pub stage_id: Option<&'a str>,
    pub queued_at: DateTime<Utc>,
}

/// `runs` are the runs of one release against the destination, and `written_at` is when a
/// writer's first block was stored: its last block can land after the next stage is queued.
pub fn stage_of<'a>(runs: &[StageRun<'a>], written_at: DateTime<Utc>) -> Option<&'a str> {
    runs.iter()
        .filter(|run| run.queued_at <= written_at)
        .max_by_key(|run| run.queued_at)
        .or_else(|| runs.iter().min_by_key(|run| run.queued_at))
        .and_then(|run| run.stage_id)
}
