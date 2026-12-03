// Dash0 overlays dash0.deployment log events on dashboards as deployment annotations.
// Translate Forest environment names to the deployment.environment.name your services report.
let environment = switch event.environment {
    // "prod" => "production",
    _ => event.environment,
};
let status = if event.type == "deployment.succeeded" { "succeeded" } else { "failed" };
let revision = if type_of(event.revision) == "map" { event.revision } else { #{} };

#{
    event_name: "dash0.deployment",
    time: event.occurred_at,
    severity: if status == "failed" { "WARN" } else { "INFO" },
    body: `${event.project} ${event.version} ${status} in ${environment}`,
    resource: #{
        "service.name": event.project,
        "service.version": event.version,
        "deployment.environment.name": environment,
        "deployment.id": event.release.id,
        "deployment.name": `${event.project}@${event.version}`,
    },
    attributes: #{
        "deployment.status": status,
        "vcs.ref.head.name": revision.branch,
        "vcs.ref.head.revision": revision.commit_sha,
        "vcs.repository.url.full": revision.repo_url,
        "forest.release.slug": event.release.slug,
        "forest.environment": event.environment,
    },
}
