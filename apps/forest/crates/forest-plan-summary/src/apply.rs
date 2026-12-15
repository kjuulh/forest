//! Count successful mutations from OpenTofu's JSON UI stream. This is not a
//! state receipt or evidence of which execution produced the stream.

use std::fmt;

use serde::{Deserialize, Serialize};

#[cfg(test)]
mod tests;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct ApplyCounts {
    pub imported: u64,
    pub added: u64,
    pub changed: u64,
    pub destroyed: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApplySummaryError {
    UnsupportedVersion,
    InvalidRecord,
    UnsupportedAction,
    FailedApply,
    IncompleteApply,
    CountMismatch,
}

impl fmt::Display for ApplySummaryError {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str(match self {
            Self::UnsupportedVersion => "unsupported OpenTofu apply output version",
            Self::InvalidRecord => "invalid OpenTofu apply output record",
            Self::UnsupportedAction => "unsupported OpenTofu apply action",
            Self::FailedApply => "OpenTofu apply failed",
            Self::IncompleteApply => "OpenTofu apply output has no final counts",
            Self::CountMismatch => "OpenTofu final counts disagree with completed mutations",
        })
    }
}

impl std::error::Error for ApplySummaryError {}

/// Feed every line from one pinned, supervised `tofu apply -json` process.
/// The accumulator holds only counts and static error categories. A caller
/// must check the process exit status and bind the result to that execution
/// and its exact backend receipts before publishing it.
#[derive(Default)]
pub struct ApplyOutput {
    version_seen: bool,
    completed: Mutations,
    terminal: Option<ApplyCounts>,
    error: Option<ApplySummaryError>,
}

#[derive(Default, PartialEq, Eq)]
struct Mutations {
    add: u64,
    change: u64,
    remove: u64,
}

#[derive(Deserialize)]
struct Record<'a> {
    #[serde(rename = "type")]
    kind: &'a str,
    tofu: Option<&'a str>,
    ui: Option<&'a str>,
    #[serde(borrow)]
    changes: Option<Changes<'a>>,
    #[serde(borrow)]
    hook: Option<Hook<'a>>,
    #[serde(borrow)]
    diagnostic: Option<Diagnostic<'a>>,
}

#[derive(Deserialize)]
struct Changes<'a> {
    operation: &'a str,
    add: u64,
    change: u64,
    remove: u64,
    import: u64,
    forget: u64,
}

#[derive(Deserialize)]
struct Hook<'a> {
    // Refresh and provisioning hooks need not carry an action.
    action: Option<&'a str>,
}

#[derive(Deserialize)]
struct Diagnostic<'a> {
    severity: &'a str,
}

impl ApplyOutput {
    /// A bad record poisons the stream even if a caller continues feeding it.
    /// Unknown informational records are ignored; their payloads are not read
    /// into the accumulator.
    pub fn observe(&mut self, line: &[u8]) -> Result<(), ApplySummaryError> {
        if let Some(error) = self.error {
            return Err(error);
        }
        let result = serde_json::from_slice(line)
            .map_err(|_| ApplySummaryError::InvalidRecord)
            .and_then(|record| self.record(record));
        self.error = result.err();
        result
    }

    pub fn finish(self, process_succeeded: bool) -> Result<ApplyCounts, ApplySummaryError> {
        if !process_succeeded {
            return Err(ApplySummaryError::FailedApply);
        }
        if let Some(error) = self.error {
            return Err(error);
        }
        self.terminal.ok_or(ApplySummaryError::IncompleteApply)
    }

    fn record(&mut self, event: Record<'_>) -> Result<(), ApplySummaryError> {
        use ApplySummaryError::{FailedApply, InvalidRecord, UnsupportedVersion};
        if !self.version_seen {
            if event.kind != "version" || event.tofu != Some("1.13.11") || event.ui != Some("1.2") {
                return Err(UnsupportedVersion);
            }
            self.version_seen = true;
            return Ok(());
        }
        match event.kind {
            "version" => Err(InvalidRecord),
            "apply_errored" => Err(FailedApply),
            "diagnostic" => match event.diagnostic.ok_or(InvalidRecord)?.severity {
                "error" => Err(FailedApply),
                "warning" => Ok(()),
                _ => Err(InvalidRecord),
            },
            "apply_complete" if self.terminal.is_none() => self.completed.record(
                event
                    .hook
                    .and_then(|hook| hook.action)
                    .ok_or(InvalidRecord)?,
            ),
            "apply_complete" => Err(InvalidRecord),
            "change_summary" if self.terminal.is_none() => {
                self.record_summary(event.changes.ok_or(InvalidRecord)?)
            }
            "change_summary" => Err(InvalidRecord),
            _ => Ok(()),
        }
    }

    fn record_summary(&mut self, changes: Changes<'_>) -> Result<(), ApplySummaryError> {
        match changes.operation {
            "plan" => return Ok(()),
            "apply" => {}
            _ => return Err(ApplySummaryError::InvalidRecord),
        }
        if changes.forget != 0 {
            return Err(ApplySummaryError::UnsupportedAction);
        }
        if self.completed
            != (Mutations {
                add: changes.add,
                change: changes.change,
                remove: changes.remove,
            })
        {
            return Err(ApplySummaryError::CountMismatch);
        }
        // OpenTofu 1.13.11 emits no apply_complete for import-only changes.
        // The successful apply summary, not the plan or a hook, owns imports.
        self.terminal = Some(ApplyCounts {
            imported: changes.import,
            added: changes.add,
            changed: changes.change,
            destroyed: changes.remove,
        });
        Ok(())
    }
}

impl Mutations {
    fn record(&mut self, action: &str) -> Result<(), ApplySummaryError> {
        let count = match action {
            "create" => &mut self.add,
            "update" => &mut self.change,
            "delete" => &mut self.remove,
            "read" => return Ok(()),
            _ => return Err(ApplySummaryError::UnsupportedAction),
        };
        *count = count
            .checked_add(1)
            .ok_or(ApplySummaryError::InvalidRecord)?;
        Ok(())
    }
}
