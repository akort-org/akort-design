//! Keeps the `.akort/` work directory of a new split project out of version control.

use crate::error::{DesignError, DesignResult};
use crate::fs::WorkspaceFs;
use crate::ir::{CapabilityDiagnostic, FilePrecondition, PlannedFileWrite};
use crate::limits::{DesignLimits, RequestMemoryBudget};
use crate::linker::{MANIFEST_FILE, sha256_hex};
use crate::split_io::split_import::BudgetedEditPlan;

/// The root file that belongs to the user's repository and counts toward no project limit.
pub(crate) const PROJECT_GITIGNORE: &str = ".gitignore";

const IGNORE_LINE: &[u8] = b".akort/";
const NOT_UPDATED: &str = "ProjectGitignoreNotUpdated";

fn names_work_dir(line: &[u8]) -> bool {
    let line = line.trim_ascii();
    let pattern = line.strip_prefix(b"!").unwrap_or(line);
    let pattern = pattern.strip_prefix(b"/").unwrap_or(pattern);
    pattern.strip_suffix(b"/").unwrap_or(pattern) == b".akort"
}

/// Returns `existing` with a last line `.akort/`, or `None` if a line already ignores or re-includes it.
fn with_work_dir_ignored(existing: &[u8]) -> Option<Vec<u8>> {
    if existing.split(|byte| *byte == b'\n').any(names_work_dir) {
        return None;
    }
    let last_break = existing.iter().rposition(|byte| *byte == b'\n');
    let line_break: &[u8] = match last_break {
        Some(at) if existing[..at].ends_with(b"\r") => b"\r\n",
        _ => b"\n",
    };
    let mut updated = Vec::with_capacity(existing.len() + IGNORE_LINE.len() + 2 * line_break.len());
    updated.extend_from_slice(existing);
    if !existing.is_empty() && !existing.ends_with(b"\n") {
        updated.extend_from_slice(line_break);
    }
    updated.extend_from_slice(IGNORE_LINE);
    updated.extend_from_slice(line_break);
    Some(updated)
}

fn read_gitignore(
    fs: &dyn WorkspaceFs,
    limits: &DesignLimits,
) -> DesignResult<Option<(Vec<u8>, FilePrecondition)>> {
    let bytes = match fs.read_bytes(PROJECT_GITIGNORE, limits.max_source_bytes) {
        Ok(bytes) => bytes,
        Err(DesignError::NotFound(_)) => return Ok(None),
        Err(err) => return Err(err),
    };
    let digest = fs.stat_digest_with_limit(PROJECT_GITIGNORE, limits.max_source_bytes)?;
    if digest.sha256 != sha256_hex(&bytes) {
        return Err(DesignError::Merge(format!(
            "`{PROJECT_GITIGNORE}` changed concurrently while it was read"
        )));
    }
    Ok(Some((bytes, FilePrecondition::from_digest(&digest))))
}

/// Adds the write that makes the root `.gitignore` ignore `.akort/` to a plan that creates `akdesign.toml`.
///
/// Any other plan stays as it is. A `.gitignore` that cannot be read gives a diagnostic instead of a write.
///
/// # Errors
/// Returns [`DesignError::Merge`] if the file changes while it is read, or [`DesignError::LimitExceeded`] on the memory budget.
pub fn plan_project_gitignore(
    fs: &dyn WorkspaceFs,
    budgeted: &mut BudgetedEditPlan,
    limits: &DesignLimits,
    budget: &RequestMemoryBudget,
) -> DesignResult<Option<CapabilityDiagnostic>> {
    let creates_project = budgeted.plan.writes.iter().any(|write| {
        write.rel_path == MANIFEST_FILE && write.precondition == FilePrecondition::Absent
    });
    if !creates_project {
        return Ok(None);
    }
    let (existing, precondition) = match read_gitignore(fs, limits) {
        Ok(found) => found.unwrap_or_default(),
        Err(err @ DesignError::Merge(_)) => return Err(err),
        Err(err) => {
            return Ok(Some(CapabilityDiagnostic {
                code: NOT_UPDATED.to_owned(),
                node_id: None,
                message: format!(
                    "`{PROJECT_GITIGNORE}` was left as it is, so add the line `.akort/` to it yourself: {err}"
                ),
            }));
        }
    };
    if let Some(contents) = with_work_dir_ignored(&existing) {
        budgeted
            .guard
            .push(budget.try_reserve(contents.capacity())?);
        budgeted.plan.writes.push(PlannedFileWrite {
            rel_path: PROJECT_GITIGNORE.to_owned(),
            contents,
            precondition,
            stream_source: None,
        });
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn appends_one_line_and_keeps_every_byte() {
        let cases: [(&[u8], &[u8]); 7] = [
            (b"", b".akort/\n"),
            (b"target\n", b"target\n.akort/\n"),
            (b"target", b"target\n.akort/\n"),
            (b"a\r\nb\r\n", b"a\r\nb\r\n.akort/\r\n"),
            (b"a\r\nb", b"a\r\nb\r\n.akort/\r\n"),
            (b"\xff\xfe\n", b"\xff\xfe\n.akort/\n"),
            (
                b"# .akort/\nx/.akort\n.akort/cache\n",
                b"# .akort/\nx/.akort\n.akort/cache\n.akort/\n",
            ),
        ];
        for (existing, expected) in cases {
            assert_eq!(with_work_dir_ignored(existing).as_deref(), Some(expected));
        }
    }

    #[test]
    fn every_spelling_and_its_negation_is_left_alone() {
        for spelling in [".akort", ".akort/", "/.akort", "/.akort/"] {
            for line in [
                spelling.to_owned(),
                format!("  {spelling} \r"),
                format!("!{spelling}"),
            ] {
                let text = format!("target\n{line}\nnode_modules\n");
                assert_eq!(with_work_dir_ignored(text.as_bytes()), None, "{line:?}");
            }
        }
    }
}
