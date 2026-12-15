use forest_domain::triggers::{TriggerPatterns, TriggerTargets};
use forest_grpc_interface::{Project, Trigger};
use forest_persistence::repositories::triggers::{TriggerRecord, TriggersError};
use tonic::Status;

pub fn to_proto(r: TriggerRecord) -> Trigger {
    Trigger {
        id: r.id.to_string(),
        name: r.name,
        enabled: r.enabled,
        branch_pattern: r.branch_pattern,
        title_pattern: r.title_pattern,
        author_pattern: r.author_pattern,
        commit_message_pattern: r.commit_message_pattern,
        source_type_pattern: r.source_type_pattern,
        target_environments: r.target_environments,
        target_destinations: r.target_destinations,
        force_release: r.force_release,
        use_pipeline: r.use_pipeline,
        created_at: r.created_at.to_rfc3339(),
        updated_at: r.updated_at.to_rfc3339(),
    }
}

pub fn patterns(
    branch: Option<String>,
    title: Option<String>,
    author: Option<String>,
    commit_message: Option<String>,
    source_type: Option<String>,
) -> TriggerPatterns {
    TriggerPatterns {
        branch,
        title,
        author,
        commit_message,
        source_type,
    }
}

/// A pattern set is written as a whole: an update that names no pattern field leaves it alone.
pub fn maybe_patterns(
    branch: Option<String>,
    title: Option<String>,
    author: Option<String>,
    commit_message: Option<String>,
    source_type: Option<String>,
) -> Option<TriggerPatterns> {
    if branch.is_none()
        && title.is_none()
        && author.is_none()
        && commit_message.is_none()
        && source_type.is_none()
    {
        return None;
    }
    Some(patterns(branch, title, author, commit_message, source_type))
}

pub fn targets(environments: Vec<String>, destinations: Vec<String>) -> TriggerTargets {
    TriggerTargets {
        environments,
        destinations,
    }
}

/// A target set is written as a whole, like the patterns.
pub fn maybe_targets(
    environments: Vec<String>,
    destinations: Vec<String>,
) -> Option<TriggerTargets> {
    if environments.is_empty() && destinations.is_empty() {
        return None;
    }
    Some(targets(environments, destinations))
}

/// Every trigger RPC carries the project it means. A missing one is a client fault rather than a
/// not-found, which is the status the handler answered with before this moved.
pub fn required_project(project: Option<Project>) -> Result<Project, Status> {
    project.ok_or_else(|| Status::internal("project is required"))
}

/// The one error conversion. A project that does not exist answers `not_found` with the store's own
/// sentence; everything else answers `internal`, whose message is the operation the entry named,
/// which is what a client read before this moved. The chain is logged as it was.
pub fn to_status(e: impl Into<TriggersError>, operation: &'static str) -> Status {
    let e = e.into();
    match &e {
        // The lookup carries its own message and its own operation, as it did when the RPC resolved
        // the project in a step of its own.
        TriggersError::MissingProject(missing) => return Status::not_found(missing.clone()),
        TriggersError::ResolveProject(cause) => {
            tracing::error!(error = %cause, "grpc internal error: resolve project: {cause:#}");
            return Status::internal("resolve project");
        }
        _ => {}
    }
    tracing::error!(error = %e, "grpc internal error: {operation}: {e:#}");
    Status::internal(operation)
}

#[cfg(test)]
mod tests {
    use chrono::DateTime;
    use forest_domain::triggers::TriggerError;
    use forest_persistence::repositories::projects::ProjectsError;
    use tonic::Code;
    use uuid::Uuid;

    use super::*;

    /// The project lookup, built the way the read model builds it rather than by hand, on the wire.
    /// A missing project is `not_found` with the sentence `release_registry::get_project_id`
    /// produced — not with the bare `organisation/project` the request carried — and a lookup that
    /// failed is `internal` under `resolve project`, not under the operation it preceded.
    #[test]
    fn the_project_lookup_keeps_its_status_and_its_message() {
        for operation in [
            "create trigger",
            "update trigger",
            "delete trigger",
            "list triggers",
        ] {
            let missing = ProjectsError::NotFound("project not found: acme/nope".into());
            let status = to_status(TriggersError::from(missing), operation);
            assert_eq!(
                (status.code(), status.message()),
                (Code::NotFound, "project not found: acme/nope")
            );
        }

        let failed = ProjectsError::Internal(anyhow::anyhow!("get project id (db)"));
        let status = to_status(TriggersError::from(failed), "create trigger");
        assert_eq!(
            (status.code(), status.message()),
            (Code::Internal, "resolve project")
        );
    }

    /// Every failure, on the wire. The codes and the wording are what clients read, so a change has
    /// to be deliberate: a refused command keeps the operation's own message, because that is the
    /// status the legacy handler reported for it.
    #[test]
    fn every_error_variant_keeps_its_status() {
        let cases = [
            (
                TriggersError::MissingProject("project not found: acme/nope".into()),
                "resolve project",
                Code::NotFound,
                "project not found: acme/nope",
            ),
            (
                TriggersError::Refused(TriggerError::AlreadyExists("my-trigger".into())),
                "create trigger",
                Code::Internal,
                "create trigger",
            ),
            (
                TriggersError::Refused(TriggerError::NoTargets),
                "create trigger",
                Code::Internal,
                "create trigger",
            ),
            (
                TriggersError::Refused(TriggerError::InvalidRegex {
                    field: "branch_pattern",
                    error: "unclosed character class".into(),
                }),
                "create trigger",
                Code::Internal,
                "create trigger",
            ),
            (
                TriggersError::Refused(TriggerError::NotFound),
                "update trigger",
                Code::Internal,
                "update trigger",
            ),
            (
                TriggersError::Refused(TriggerError::Deleted),
                "update trigger",
                Code::Internal,
                "update trigger",
            ),
            (
                TriggersError::Refused(TriggerError::AlreadyDeleted),
                "delete trigger",
                Code::Internal,
                "delete trigger",
            ),
            (
                TriggersError::Internal(anyhow::anyhow!("detach trigger from its rule set")),
                "detach trigger from its rule set",
                Code::Internal,
                "detach trigger from its rule set",
            ),
        ];
        for (error, operation, code, message) in cases {
            let status = to_status(error, operation);
            assert_eq!((status.code(), status.message()), (code, message));
        }

        // A port failure arrives as its own error, and the entry names the operation it was doing.
        let status = to_status(
            anyhow::anyhow!("reconcile organisation rule set acme/release for project site"),
            "reconcile org rule sets for project",
        );
        assert_eq!(
            (status.code(), status.message()),
            (Code::Internal, "reconcile org rule sets for project")
        );
    }

    /// A stored trigger, on the wire: the field mapping and the timestamp format both matter,
    /// because a client parses them.
    #[test]
    fn a_record_keeps_its_wire_message() {
        let at: DateTime<chrono::Utc> = "2026-12-03T12:00:00Z".parse().unwrap();
        let record = TriggerRecord {
            id: Uuid::from_u128(7),
            project_id: Uuid::from_u128(1),
            name: "my-trigger".into(),
            enabled: false,
            branch_pattern: Some("^main$".into()),
            title_pattern: None,
            author_pattern: Some("alice".into()),
            commit_message_pattern: None,
            source_type_pattern: Some("ci".into()),
            target_environments: vec!["production".into()],
            target_destinations: vec!["dest-1".into()],
            force_release: true,
            use_pipeline: false,
            created_at: at,
            updated_at: at,
        };

        assert_eq!(
            to_proto(record),
            Trigger {
                id: "00000000-0000-0000-0000-000000000007".into(),
                name: "my-trigger".into(),
                enabled: false,
                branch_pattern: Some("^main$".into()),
                title_pattern: None,
                author_pattern: Some("alice".into()),
                commit_message_pattern: None,
                source_type_pattern: Some("ci".into()),
                target_environments: vec!["production".into()],
                target_destinations: vec!["dest-1".into()],
                force_release: true,
                use_pipeline: false,
                created_at: "2026-12-03T12:00:00+00:00".into(),
                updated_at: "2026-12-03T12:00:00+00:00".into(),
            }
        );
    }

    /// An update writes a group only when the request names one of its fields.
    #[test]
    fn an_update_that_names_nothing_leaves_the_groups_alone() {
        assert_eq!(maybe_patterns(None, None, None, None, None), None);
        assert_eq!(maybe_targets(vec![], vec![]), None);
        assert_eq!(
            maybe_targets(vec!["production".into()], vec![]),
            Some(targets(vec!["production".into()], vec![]))
        );
        assert_eq!(
            maybe_patterns(None, Some("^main$".into()), None, None, None),
            Some(patterns(None, Some("^main$".into()), None, None, None))
        );
    }

    #[test]
    fn a_missing_project_is_an_internal_fault_not_a_not_found() {
        let status = required_project(None).unwrap_err();
        assert_eq!(
            (status.code(), status.message()),
            (Code::Internal, "project is required")
        );

        let project = Project {
            organisation: "acme".into(),
            project: "site".into(),
            ..Default::default()
        };
        assert_eq!(required_project(Some(project.clone())).unwrap(), project);
    }
}
