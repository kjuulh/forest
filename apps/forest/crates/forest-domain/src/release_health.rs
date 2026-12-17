pub fn aggregate_status<'a>(mut statuses: impl Iterator<Item = &'a str> + Clone) -> &'static str {
    if statuses.clone().next().is_none() {
        return "UNSPECIFIED";
    }

    let all_healthy = statuses.clone().all(|status| status == "HEALTHY");
    if all_healthy {
        return "HEALTHY";
    }

    let any_unhealthy = statuses.clone().any(|status| status == "UNHEALTHY");
    if any_unhealthy {
        return "UNHEALTHY";
    }

    let any_degraded = statuses.any(|status| status == "DEGRADED");
    if any_degraded {
        return "DEGRADED";
    }

    "PROGRESSING"
}
