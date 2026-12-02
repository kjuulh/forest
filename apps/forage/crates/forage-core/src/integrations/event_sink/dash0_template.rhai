// Dash0 overlays dash0.deployment log events on dashboards as deployment annotations.
let status = if event.type == "deployment.succeeded" { "succeeded" } else { "failed" };
let revision = if type_of(event.revision) == "map" { event.revision } else { #{} };

#{
    event_name: "dash0.deployment",
    time: event.occurred_at,
    severity: if status == "failed" { "WARN" } else { "INFO" },
    body: `${event.project} ${event.version} ${status} in ${event.environment}`,
    resource: #{
        "service.name": event.project,
        "service.version": event.version,
        "deployment.environment.name": event.environment,
        "deployment.id": event.release.id,
        "deployment.name": `${event.project}@${event.version}`,
    },
    attributes: #{
        "deployment.status": status,
        "vcs.ref.head.name": revision.branch,
        "vcs.ref.head.revision": revision.commit_sha,
        "vcs.repository.url.full": revision.repo_url,
        "forest.release.slug": event.release.slug,
    },
}
