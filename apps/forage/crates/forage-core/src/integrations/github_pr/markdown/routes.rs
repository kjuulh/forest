use std::fmt::{self, Write};

use super::super::*;
use super::{Markdown, labels, project_scope, scope};

pub(super) fn comparison(
    out: &mut Markdown,
    target: &PrTarget,
    route: &RouteComparison<'_>,
) -> fmt::Result {
    out.block(|out| {
        writeln!(
            out,
            "Target branch: {}  \nHead: {}  \nBase: {}  \nResolved at: {}",
            route.target_branch,
            Label(target.head_sha()),
            Label(route.base_sha.as_str()),
            route.resolved_at.format("%Y-%m-%d %H:%M:%S UTC")
        )
    })?;
    snapshot(out, "Base route", route.before)?;
    snapshot(out, "Candidate merge route", route.candidate)?;
    if let Some(registered) = route.registered {
        snapshot(out, "Current registered route (fallback)", registered)?;
    }
    Ok(())
}

fn snapshot(out: &mut Markdown, heading: &str, snapshot: RouteSnapshot<'_>) -> fmt::Result {
    out.block(|out| {
        writeln!(out, "\n### {heading}\n")?;
        let notice = match snapshot {
            RouteSnapshot::Resolved([]) => "No route facts supplied.",
            RouteSnapshot::Resolved(_) => return Ok(()),
            RouteSnapshot::NoMatch => "No trigger matches.",
            RouteSnapshot::Unavailable(reason) => unavailable_notice(reason),
        };
        writeln!(out, "{notice}")
    })?;
    if let RouteSnapshot::Resolved(routes) = snapshot {
        for route in routes {
            out.block(|out| trigger(out, route))?;
            for stage in route.stages {
                out.block(|out| stage_dependencies(out, stage))?;
            }
        }
    }
    Ok(())
}

fn unavailable_notice(reason: RouteUnavailable) -> &'static str {
    match reason {
        RouteUnavailable::MergeConflict => "Route unavailable: merge conflict.",
        RouteUnavailable::CandidateUnavailable => {
            "Route unavailable: candidate merge tree unavailable."
        }
        RouteUnavailable::ResolutionFailed => "Route unavailable: resolution failed.",
        RouteUnavailable::Stale => "Route is stale; current rollout is not known.",
    }
}

fn trigger(out: &mut Markdown, route: &ResolvedRoute<'_>) -> fmt::Result {
    route_scope(out, route.disposition)?;
    write!(out, "  - Trigger: {} — ", route.trigger)?;
    match route.provenance {
        Provenance::Project => out.write_str("Project trigger")?,
        Provenance::ProjectOverride => out.write_str("Project override")?,
        Provenance::Preset(preset) => write!(out, "Preset {preset}")?,
    }
    if let Some(pipeline) = route.pipeline {
        write!(out, "; Pipeline: {pipeline}")?;
    }
    disposition(out, route.disposition)
}

fn route_scope(out: &mut Markdown, disposition: RouteDisposition<'_>) -> fmt::Result {
    let target = match disposition {
        RouteDisposition::Enabled(selected) => return scope(out, selected),
        RouteDisposition::Disabled { target, .. }
        | RouteDisposition::Conditional { target, .. } => target,
        RouteDisposition::EmptySelection {
            project,
            environment,
        } => RouteTarget::Project {
            project,
            environment,
        },
    };
    match target {
        RouteTarget::Selected(selected) => scope(out, selected),
        RouteTarget::Project {
            project,
            environment,
        } => {
            project_scope(out, project, environment)?;
            writeln!(out)
        }
    }
}

fn disposition(out: &mut Markdown, disposition: RouteDisposition<'_>) -> fmt::Result {
    let notice = match disposition {
        RouteDisposition::Enabled(_) => "Enabled",
        RouteDisposition::EmptySelection { .. } => "No destinations selected",
        RouteDisposition::Disabled { reason, .. } => match reason {
            DisabledReason::TriggerDisabled => "Trigger disabled",
            DisabledReason::PipelineDisabled => "Pipeline disabled",
            DisabledReason::MissingPipeline => "Pipeline missing",
            DisabledReason::BranchPolicy => "Branch policy refused the route",
        },
        RouteDisposition::Conditional {
            first, additional, ..
        } => {
            write!(out, " — Conditional: {first}")?;
            for condition in additional {
                write!(out, ", {condition}")?;
            }
            return writeln!(out);
        }
    };
    writeln!(out, " — {notice}")
}

fn stage_dependencies(out: &mut Markdown, stage: &RouteStage<'_>) -> fmt::Result {
    write!(out, "  - Stage: {}", stage.name)?;
    if !stage.depends_on.is_empty() {
        out.write_str(" — Depends on: ")?;
        labels(out, stage.depends_on)?;
    }
    for gate in stage.gates {
        let gate = match gate {
            StageGate::BranchPolicy(PolicyMode::Shadow) => "Branch policy (shadow)",
            StageGate::BranchPolicy(PolicyMode::Enforced) => "Branch policy (enforced)",
            StageGate::Soak => "Soak gate",
            StageGate::Approval(ApprovalPolicy::Human) => "Human approval",
            StageGate::Approval(ApprovalPolicy::Automatic) => "Automatic approval",
        };
        write!(out, " — {gate}")?;
    }
    writeln!(out)
}

impl fmt::Display for Condition {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str(match self {
            Self::MergeTitle => "merge title unknown",
            Self::MergeMessage => "merge message unknown",
            Self::MergeActor => "merge actor unknown",
            Self::SourceType => "release source unknown",
            Self::PlanFacts => "plan facts unavailable",
        })
    }
}
