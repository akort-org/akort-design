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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WorkDirRule {
    Ignore,
    Negate,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WorkDirIgnoreState {
    NotMatched,
    Ignored,
    Negated,
}

fn strip_unescaped_trailing_spaces(line: &[u8]) -> &[u8] {
    let mut end = line.len();
    while end > 0 && line[end - 1] == b' ' {
        let mut backslashes = 0usize;
        let mut i = end - 1;
        while i > 0 && line[i - 1] == b'\\' {
            backslashes += 1;
            i -= 1;
        }
        if backslashes % 2 == 1 {
            break;
        }
        end -= 1;
    }
    &line[..end]
}

fn unescape_pattern(raw: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(raw.len());
    let mut i = 0usize;
    while i < raw.len() {
        if raw[i] == b'\\' {
            let next = *raw.get(i + 1)?;
            out.push(next);
            i += 2;
        } else {
            out.push(raw[i]);
            i += 1;
        }
    }
    Some(out)
}

/// Classifies one `.gitignore` line under Git's whitespace, escape, and negation rules for root `.akort/`.
fn classify_work_dir_line(raw_line: &[u8]) -> Option<WorkDirRule> {
    let line = raw_line.strip_suffix(b"\r").unwrap_or(raw_line);
    if line.is_empty() || line[0] == b'#' {
        return None;
    }
    let line = strip_unescaped_trailing_spaces(line);
    if line.is_empty() {
        return None;
    }
    let (rule, pattern) = if let Some(rest) = line.strip_prefix(b"!") {
        (WorkDirRule::Negate, rest)
    } else {
        (WorkDirRule::Ignore, line)
    };
    let pattern = pattern.strip_prefix(b"/").unwrap_or(pattern);
    let pattern = if pattern.ends_with(b"/") {
        let mut backslashes = 0usize;
        let mut i = pattern.len() - 1;
        while i > 0 && pattern[i - 1] == b'\\' {
            backslashes += 1;
            i -= 1;
        }
        if backslashes.is_multiple_of(2) {
            &pattern[..pattern.len() - 1]
        } else {
            pattern
        }
    } else {
        pattern
    };
    let unescaped = unescape_pattern(pattern)?;
    (unescaped == b".akort").then_some(rule)
}

fn classify_work_dir_ignore(existing: &[u8]) -> WorkDirIgnoreState {
    let body = existing.strip_prefix(b"\xef\xbb\xbf").unwrap_or(existing);
    let mut last: Option<WorkDirRule> = None;
    for line in body.split(|byte| *byte == b'\n') {
        if let Some(rule) = classify_work_dir_line(line) {
            last = Some(rule);
        }
    }
    match last {
        None => WorkDirIgnoreState::NotMatched,
        Some(WorkDirRule::Ignore) => WorkDirIgnoreState::Ignored,
        Some(WorkDirRule::Negate) => WorkDirIgnoreState::Negated,
    }
}

fn append_work_dir_ignore(existing: &[u8]) -> Vec<u8> {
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
    updated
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
/// Any other plan stays as it is. A `.gitignore` that cannot be read or that re-includes `.akort/`
/// via a later negation rule gives a diagnostic instead of a write.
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
    match classify_work_dir_ignore(&existing) {
        WorkDirIgnoreState::Ignored => Ok(None),
        WorkDirIgnoreState::Negated => Ok(Some(CapabilityDiagnostic {
            code: NOT_UPDATED.to_owned(),
            node_id: None,
            message: format!(
                "`{PROJECT_GITIGNORE}` re-includes `.akort/` via a negation rule, so it was left as it is"
            ),
        })),
        WorkDirIgnoreState::NotMatched => {
            let contents = append_work_dir_ignore(&existing);
            budgeted
                .guard
                .push(budget.try_reserve(contents.capacity())?);
            budgeted.plan.writes.push(PlannedFileWrite {
                rel_path: PROJECT_GITIGNORE.to_owned(),
                contents,
                precondition,
                stream_source: None,
            });
            Ok(None)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn appends_one_line_and_keeps_every_byte() {
        let cases: [(&[u8], &[u8]); 8] = [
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
            (b"  .akort/\n", b"  .akort/\n.akort/\n"),
        ];
        for (existing, expected) in cases {
            assert_eq!(
                classify_work_dir_ignore(existing),
                WorkDirIgnoreState::NotMatched,
                "{existing:?}"
            );
            assert_eq!(append_work_dir_ignore(existing), expected);
        }
    }

    #[test]
    fn git_whitespace_escapes_and_last_match_rules() {
        for spelling in [".akort", ".akort/", "/.akort", "/.akort/", "\\.akort/"] {
            for line in [spelling.to_owned(), format!("{spelling}   \r")] {
                let text = format!("target\n{line}\nnode_modules\n");
                assert_eq!(
                    classify_work_dir_ignore(text.as_bytes()),
                    WorkDirIgnoreState::Ignored,
                    "{line:?}"
                );
            }
            let negated = format!("target\n!{spelling}\nnode_modules\n");
            assert_eq!(
                classify_work_dir_ignore(negated.as_bytes()),
                WorkDirIgnoreState::Negated,
                "negated {spelling:?}"
            );
        }

        assert_eq!(
            classify_work_dir_ignore(b".akort/\n!.akort/\n"),
            WorkDirIgnoreState::Negated
        );
        assert_eq!(
            classify_work_dir_ignore(b"!.akort/\n.akort/\n"),
            WorkDirIgnoreState::Ignored
        );
        assert_eq!(
            classify_work_dir_ignore(b"\xef\xbb\xbf.akort/\n"),
            WorkDirIgnoreState::Ignored
        );

        for non_matching in [
            b" .akort/\n".as_slice(),
            b"  .akort/\n",
            b".akort/\t\n",
            b".akort/\\ \n",
            b".akort/  \\ \n",
            b".akort/   \\\n",
            b".akort\\\\\n",
            b"/.akort//\n",
            b"\\!.akort/\n",
        ] {
            assert_eq!(
                classify_work_dir_ignore(non_matching),
                WorkDirIgnoreState::NotMatched,
                "{non_matching:?}"
            );
        }
    }
}
