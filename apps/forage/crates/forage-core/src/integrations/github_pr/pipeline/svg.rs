use std::fmt::Write;

use super::{Node, Row};

pub(super) fn render(row: &Row<'_>) -> String {
    let mut counts = String::new();
    if let Some([add, change, destroy, replace, import]) = row.counts {
        write!(counts, "+{add}  ~{change}  −{destroy}").unwrap();
        if replace != 0 {
            write!(counts, "  {replace} replace").unwrap();
        }
        if import != 0 {
            write!(counts, "  {import} import").unwrap();
        }
        if let Some(forget) = row.forgotten {
            write!(counts, "  {forget} forget").unwrap();
        }
    }
    let name_width = 24 + row.destination.len() * 8;
    let end = name_width + if row.rollout.is_some() { 306 } else { 96 };
    let width = end
        + if counts.is_empty() {
            0
        } else {
            22 + counts.chars().count() * 8
        };
    // Opaque local fills keep the same contrast on light and dark pages.
    let mut svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="32" viewBox="0 0 {width} 32" font-family="monospace" font-size="12" fill="#253346"><rect y="1" width="{width}" height="30" rx="8" fill="#edf1f6"/><text x="12" y="20" font-weight="bold">{}</text>"##,
        row.destination
    );
    if let Some([gate, deploy]) = row.rollout {
        write!(
            svg,
            r##"<path d="M{name_width} 16h298" stroke="#94a3b8"/>"##
        )
        .unwrap();
        pill(&mut svg, name_width, 74, "Plan", row.plan);
        pill(&mut svg, name_width + 90, 102, "Approval", gate);
        pill(&mut svg, name_width + 208, 90, "Deploy", deploy);
    } else {
        pill(&mut svg, name_width, 90, "Preview", row.plan);
    }
    if !counts.is_empty() {
        write!(
            svg,
            r#"<text x="{}" y="20" xml:space="preserve">{counts}</text>"#,
            end + 6
        )
        .unwrap();
    }
    svg.push_str("</svg>");
    svg
}

fn pill(svg: &mut String, x: usize, width: usize, name: &str, state: Node) {
    let (label, fill, ink, icon) = match state {
        Node::Queued => ("pending", "#fff", "#516073", "M15 16h4"),
        Node::Running => ("running", "#dbeafe", "#194da2", "M17 12v4l3 2"),
        Node::Waiting => ("waiting", "#ffedbc", "#804600", "M15 14v4m4-4v4"),
        Node::Done => ("complete", "#ccf4e3", "#096047", "M14 16l2 2 4-4"),
        Node::Stopped => ("stopped", "#e2e8f0", "#374151", "M13 20l8-8"),
        Node::Failed => ("failed", "#ffe0e4", "#9e2039", "M15 14l4 4m0-4-4 4"),
    };
    write!(svg, r#"<g transform="translate({x})" fill="{ink}"><title>{name}: {label}</title><rect y="5" width="{width}" height="22" rx="11" fill="{fill}"/><g fill="none" stroke="{ink}" stroke-width="1.5" stroke-linecap="round"><circle cx="17" cy="16" r="6"/><path d="{icon}"/></g><text x="30" y="20">{name}</text></g>"#).unwrap();
}
