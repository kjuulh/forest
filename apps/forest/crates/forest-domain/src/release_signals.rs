pub const VALID_STATUSES: [&str; 5] =
    ["HEALTHY", "PROGRESSING", "DEGRADED", "UNHEALTHY", "MISSING"];

pub fn is_valid_status(status: &str) -> bool {
    VALID_STATUSES.contains(&status)
}
