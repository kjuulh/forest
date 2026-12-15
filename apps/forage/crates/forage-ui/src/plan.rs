#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanText<'a> {
    pub summaries: Vec<PlanSummary>,
    pub segments: Vec<PlanSegment<'a>>,
    pub refresh_lines: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanSegment<'a> {
    pub text: &'a str,
    pub refresh: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanSummary {
    pub root: Option<String>,
    pub counts: Vec<PlanCount>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanCount {
    pub count: u64,
    pub action: String,
}

impl PlanCount {
    pub fn text(&self) -> String {
        format!("{} to {}", self.count, self.action)
    }

    pub fn tone(&self) -> &'static str {
        if self.count == 0 {
            return "none";
        }
        match self.action.as_str() {
            "destroy" => "destroy",
            "change" => "change",
            "add" => "add",
            "import" => "import",
            _ => "other",
        }
    }

    pub fn classes(&self) -> &'static str {
        match self.tone() {
            "none" => "text-gray-500",
            "destroy" => "text-red-700 font-semibold",
            "change" => "text-amber-700 font-semibold",
            "add" => "text-green-700 font-semibold",
            "import" => "text-blue-700 font-semibold",
            _ => "text-gray-800 font-semibold",
        }
    }
}

const REFRESH_PHRASES: [&str; 5] = [
    ": Refreshing state...",
    ": Reading...",
    ": Read complete after ",
    ": Still reading...",
    ": Preparing import...",
];

fn is_refresh(line: &str) -> bool {
    !line.starts_with(char::is_whitespace) && REFRESH_PHRASES.iter().any(|p| line.contains(p))
}

fn root_header(line: &str) -> Option<&str> {
    line.strip_prefix("── ")?.strip_suffix(" ──")
}

fn parse_summary(line: &str) -> Option<Vec<PlanCount>> {
    if line.starts_with("No changes.") {
        return Some(Vec::new());
    }
    let items = line.strip_prefix("Plan: ")?.strip_suffix('.')?;
    items
        .split(", ")
        .map(|item| {
            let (count, action) = item.split_once(" to ")?;
            let count_ok = !count.is_empty() && count.bytes().all(|b| b.is_ascii_digit());
            let action_ok = !action.is_empty() && action.bytes().all(|b| b.is_ascii_lowercase());
            Some(PlanCount {
                count: count_ok.then(|| count.parse().ok())??,
                action: action_ok.then(|| action.to_string())?,
            })
        })
        .collect()
}

impl<'a> PlanText<'a> {
    pub fn parse(text: &'a str) -> Self {
        let mut segments: Vec<PlanSegment<'a>> = Vec::new();
        let mut refresh_lines = 0;
        let mut roots: Vec<(Option<String>, Vec<Vec<PlanCount>>)> = vec![(None, Vec::new())];
        let mut start = 0;
        for line in text.split_inclusive('\n') {
            let end = start + line.len();
            let bare = line.trim_end_matches(['\n', '\r']);
            let after_refresh = segments.last().is_some_and(|s| s.refresh);
            let counted = is_refresh(bare);
            let refresh = counted || (after_refresh && bare.trim().is_empty());
            if counted {
                refresh_lines += 1;
            } else if let Some(root) = root_header(bare) {
                roots.push((Some(root.to_string()), Vec::new()));
            } else if let Some(counts) = parse_summary(bare) {
                roots
                    .last_mut()
                    .expect("seeded with one root")
                    .1
                    .push(counts);
            }
            match segments.last_mut() {
                Some(last) if last.refresh == refresh => {
                    let from = end - last.text.len() - line.len();
                    last.text = &text[from..end];
                }
                _ => segments.push(PlanSegment {
                    text: &text[start..end],
                    refresh,
                }),
            }
            start = end;
        }

        if roots.len() > 1 && roots[0].1.is_empty() {
            roots.remove(0);
        }
        let summaries = if roots.iter().all(|(_, s)| s.len() == 1) {
            let labelled = roots.len() > 1;
            roots
                .into_iter()
                .map(|(root, mut s)| PlanSummary {
                    root: root.filter(|_| labelled),
                    counts: s.pop().expect("exactly one"),
                })
                .collect()
        } else {
            Vec::new()
        };

        PlanText {
            summaries,
            segments,
            refresh_lines,
        }
    }

    pub fn refresh_toggle_label(&self) -> String {
        match self.refresh_lines {
            1 => "Show 1 refresh line".to_string(),
            n => format!("Show {n} refresh lines"),
        }
    }
}
