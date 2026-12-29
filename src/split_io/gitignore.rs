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

const WORK_DIR: &str = ".akort";

/// Files as they lie in the work directory.
const WORK_FILES: [&str; 5] = [
    ".akort/file",
    ".akort/design.lock",
    ".akort/tx/staging/file",
    ".akort/conflicts/file",
    ".akort/design-cache/dl/file",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WorkDirIgnoreState {
    NotMatched,
    Ignored,
    Negated,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Verdict {
    Ignore,
    Negate,
}

/// One line of a `.gitignore`, taken apart as Git's `parse_path_pattern` does.
struct Rule<'a> {
    verdict: Verdict,
    directory_only: bool,
    /// Without a slash the pattern meets the last name of a path, else the whole path.
    name_only: bool,
    pattern: &'a [u8],
}

fn strip_unescaped_trailing_spaces(line: &[u8]) -> &[u8] {
    let mut end = 0usize;
    let mut at = 0usize;
    while at < line.len() {
        let step = if line[at] == b'\\' { 2 } else { 1 };
        if line[at] != b' ' {
            end = (at + step).min(line.len());
        }
        at += step;
    }
    &line[..end]
}

impl<'a> Rule<'a> {
    fn parse(raw_line: &'a [u8]) -> Option<Self> {
        let line = raw_line.strip_suffix(b"\r").unwrap_or(raw_line);
        // Git reads a line as a C string.
        let line = line.split(|byte| *byte == 0).next().unwrap_or(line);
        if line.starts_with(b"#") {
            return None;
        }
        let line = strip_unescaped_trailing_spaces(line);
        let (verdict, pattern) = match line.strip_prefix(b"!") {
            Some(rest) => (Verdict::Negate, rest),
            None => (Verdict::Ignore, line),
        };
        let (directory_only, pattern) = match pattern.strip_suffix(b"/") {
            Some(rest) => (true, rest),
            None => (false, pattern),
        };
        (!pattern.is_empty()).then(|| Self {
            verdict,
            directory_only,
            name_only: !pattern.contains(&b'/'),
            pattern,
        })
    }

    fn matches(&self, path: &str, is_dir: bool) -> bool {
        if self.directory_only && !is_dir {
            return false;
        }
        if self.name_only {
            let name = path.rsplit('/').next().unwrap_or(path);
            return glob_matches(self.pattern, name.as_bytes());
        }
        let pattern = self.pattern.strip_prefix(b"/").unwrap_or(self.pattern);
        glob_matches(pattern, path.as_bytes())
    }
}

/// Bytes a `[...]` of a pattern stands for.
struct ByteSet {
    bytes: [bool; 256],
    negated: bool,
}

impl ByteSet {
    /// Reads the set behind its `[`; gives it with the position behind its `]`, or `None` if it is malformed.
    fn parse(pattern: &[u8], mut at: usize) -> Option<(Self, usize)> {
        let negated = matches!(pattern.get(at), Some(b'!' | b'^'));
        at += usize::from(negated);
        let mut bytes = [false; 256];
        // Start of a possible range; none right behind a range or a class.
        let mut previous: Option<u8> = None;
        let mut first = true;
        loop {
            let byte = *pattern.get(at)?;
            if byte == b']' && !first {
                return Some((Self { bytes, negated }, at + 1));
            }
            first = false;
            let next = pattern.get(at + 1).copied();
            if byte == b'-'
                && let Some(low) = previous
                && next.is_some_and(|end| end != b']')
            {
                at += 1;
                if pattern[at] == b'\\' {
                    at += 1;
                }
                let high = *pattern.get(at)?;
                for inside in low..=high {
                    bytes[usize::from(inside)] = true;
                }
                previous = None;
            } else if byte == b'['
                && next == Some(b':')
                && let Some(len) = pattern[at + 2..].iter().position(|b| *b == b']')
                && len > 0
                && pattern[at + 1 + len] == b':'
            {
                let class = byte_class(&pattern[at + 2..at + 1 + len])?;
                for inside in 0..=u8::MAX {
                    bytes[usize::from(inside)] |= class(&inside);
                }
                at += 2 + len;
                previous = None;
            } else {
                if byte == b'\\' {
                    at += 1;
                }
                let own = *pattern.get(at)?;
                bytes[usize::from(own)] = true;
                previous = Some(own);
            }
            at += 1;
        }
    }

    fn holds(&self, byte: u8) -> bool {
        byte != b'/' && self.bytes[usize::from(byte)] != self.negated
    }
}

fn byte_class(name: &[u8]) -> Option<fn(&u8) -> bool> {
    Some(match name {
        b"alnum" => u8::is_ascii_alphanumeric,
        b"alpha" => u8::is_ascii_alphabetic,
        b"blank" => |byte| matches!(byte, b' ' | b'\t'),
        b"cntrl" => u8::is_ascii_control,
        b"digit" => u8::is_ascii_digit,
        b"graph" => u8::is_ascii_graphic,
        b"lower" => u8::is_ascii_lowercase,
        b"print" => |byte| matches!(byte, b' '..=b'~'),
        b"punct" => u8::is_ascii_punctuation,
        b"space" => u8::is_ascii_whitespace,
        b"upper" => u8::is_ascii_uppercase,
        b"xdigit" => u8::is_ascii_hexdigit,
        _ => return None,
    })
}

/// Git's `wildmatch` with `WM_PATHNAME`: `reached[i]` says that the pattern so far can stand for `text[..i]`.
fn glob_matches(pattern: &[u8], text: &[u8]) -> bool {
    let mut reached = vec![false; text.len() + 1];
    reached[0] = true;
    let mut at = 0usize;
    while at < pattern.len() {
        if !reached.contains(&true) {
            return false;
        }
        if pattern[at] == b'*' {
            let stars = pattern[at..].iter().take_while(|b| **b == b'*').count();
            let rest = &pattern[at + stars..];
            let deep = stars > 1
                && (at == 0 || pattern[at - 1] == b'/')
                && (rest.is_empty() || rest.starts_with(b"/") || rest.starts_with(b"\\/"));
            at += stars;
            let before = reached.clone();
            for i in 1..reached.len() {
                reached[i] |= reached[i - 1] && (deep || text[i - 1] != b'/');
            }
            // `**/` also stands for no directory at all.
            if deep && rest.starts_with(b"/") {
                for i in (1..reached.len()).rev() {
                    reached[i] = before[i] || (reached[i - 1] && text[i - 1] == b'/');
                }
                reached[0] = before[0];
                at += 1;
            }
            continue;
        }
        let set = match pattern[at] {
            b'[' => match ByteSet::parse(pattern, at + 1) {
                Some((set, end)) => {
                    at = end;
                    Some(set)
                }
                None => return false,
            },
            _ => None,
        };
        let mut wanted = None;
        if set.is_none() {
            if pattern[at] != b'?' {
                at += usize::from(pattern[at] == b'\\');
                let Some(byte) = pattern.get(at) else {
                    return false;
                };
                wanted = Some(*byte);
            }
            at += 1;
        }
        for i in (0..text.len()).rev() {
            let fits = match (&set, wanted) {
                (Some(set), _) => set.holds(text[i]),
                (None, Some(byte)) => text[i] == byte,
                (None, None) => text[i] != b'/',
            };
            reached[i + 1] = reached[i] && fits;
        }
        reached[0] = false;
    }
    reached[text.len()]
}

/// What the last rule that matches says about `path`; nothing below an ignored directory can be re-included.
fn verdict_for(rules: &[Rule<'_>], path: &str, is_dir: bool) -> Option<Verdict> {
    let last = |path: &str, is_dir: bool| {
        let mut newest_first = rules.iter().rev();
        newest_first
            .find(|rule| rule.matches(path, is_dir))
            .map(|rule| rule.verdict)
    };
    let mut parents = path.match_indices('/').map(|(at, _)| &path[..at]);
    if parents.any(|parent| last(parent, true) == Some(Verdict::Ignore)) {
        return Some(Verdict::Ignore);
    }
    last(path, is_dir)
}

fn parse_rules(existing: &[u8]) -> Vec<Rule<'_>> {
    let body = existing.strip_prefix(b"\xef\xbb\xbf").unwrap_or(existing);
    body.split(|byte| *byte == b'\n')
        .filter_map(Rule::parse)
        .collect()
}

impl Rule<'_> {
    /// Whether the rule names the work directory, or something inside it, and does not just meet it as `*` does.
    fn is_about_work_dir(&self) -> bool {
        let pattern = self.pattern.strip_prefix(b"/").unwrap_or(self.pattern);
        let first = pattern.split(|byte| *byte == b'/').next().unwrap_or(b"");
        first.iter().any(u8::is_ascii_alphanumeric) && glob_matches(first, WORK_DIR.as_bytes())
    }
}

fn classify_work_dir_ignore(existing: &[u8]) -> WorkDirIgnoreState {
    let rules = parse_rules(existing);
    // Only this says something about every file: Git never looks into an ignored directory.
    if verdict_for(&rules, WORK_DIR, true) == Some(Verdict::Ignore) {
        return WorkDirIgnoreState::Ignored;
    }
    let is_negation = |rule: &&Rule<'_>| rule.verdict == Verdict::Negate;
    if rules
        .iter()
        .filter(is_negation)
        .any(Rule::is_about_work_dir)
    {
        return WorkDirIgnoreState::Negated;
    }
    // Such as `.akort/*`. With exceptions about, a few files would prove nothing for the others.
    let mut files = WORK_FILES.iter();
    if !rules.iter().any(|rule| is_negation(&rule))
        && files.all(|file| verdict_for(&rules, file, false) == Some(Verdict::Ignore))
    {
        return WorkDirIgnoreState::Ignored;
    }
    WorkDirIgnoreState::NotMatched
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
                "`{PROJECT_GITIGNORE}` re-includes `.akort/` or files in it with a `!` rule, so it was left as it is"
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
#[path = "gitignore_tests.rs"]
mod tests;
