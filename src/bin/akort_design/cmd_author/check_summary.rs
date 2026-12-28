use std::collections::BTreeMap;
use std::fmt::Write as _;

use akort_design::ir::{LintIssue, LintSeverity};

use crate::io_util::shell_quote;

const MAX_RULES: usize = 8;

/// The warnings among `issues` per rule, most frequent first, and the command that lists them.
pub(super) fn warning_summary(issues: &[LintIssue], lint_command: &str) -> String {
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    let warnings = issues
        .iter()
        .filter(|issue| issue.severity == LintSeverity::Warning);
    for issue in warnings {
        *counts.entry(&issue.rule).or_default() += 1;
    }
    let mut rules: Vec<(&str, usize)> = counts.into_iter().collect();
    // Stable, so equal counts keep the name order of the map.
    rules.sort_by_key(|&(_, count)| std::cmp::Reverse(count));
    let (shown, rest) = rules.split_at(rules.len().min(MAX_RULES));

    let mut out = String::new();
    for (rule, count) in shown {
        let _ = writeln!(out, "  {count:>5}  {rule}");
    }
    if !rest.is_empty() {
        let left: usize = rest.iter().map(|&(_, count)| count).sum();
        let _ = writeln!(
            out,
            "  ... and {} more rule(s) ({left} warnings)",
            rest.len()
        );
    }
    // `lint` does not read `min_duplicate_nodes` and the overlap limits of the manifest.
    let _ = writeln!(
        out,
        "Run `{lint_command}` for details (it uses the default duplicate and overlap limits, not those of akdesign.toml)"
    );
    out
}

pub(super) fn lint_command(root: Option<&str>, large_file: bool, file: &str) -> String {
    let mut command = "akort-design".to_owned();
    if let Some(root) = root {
        let _ = write!(command, " --root {}", shell_quote(root));
    }
    if large_file {
        command.push_str(" --large-file");
    }
    let _ = write!(command, " lint {}", shell_quote(file));
    command
}

#[cfg(test)]
mod tests {
    use super::*;

    fn issues(rule: &str, severity: LintSeverity, count: usize) -> Vec<LintIssue> {
        let issue = LintIssue {
            rule: rule.to_owned(),
            severity,
            node_id: None,
            file: None,
            line: None,
            message: String::new(),
            fix_hint: None,
        };
        vec![issue; count]
    }

    /// The lines before the hint.
    fn lines(issues: &[LintIssue]) -> Vec<String> {
        let summary = warning_summary(issues, "akort-design lint f");
        let mut lines: Vec<String> = summary.lines().map(|l| l.trim().to_owned()).collect();
        let hint = lines.pop().expect("hint");
        assert!(hint.starts_with("Run `akort-design lint f` for details"));
        lines
    }

    #[test]
    fn counts_warnings_only_and_breaks_ties_by_name() {
        let all = [
            issues("b", LintSeverity::Warning, 2),
            issues("c", LintSeverity::Warning, 3),
            issues("a", LintSeverity::Warning, 2),
            issues("a", LintSeverity::Info, 9),
            issues("d", LintSeverity::Error, 9),
        ]
        .concat();
        assert_eq!(lines(&all), ["3  c", "2  a", "2  b"]);
    }

    #[test]
    fn the_rules_past_the_cap_are_summed() {
        let ranked = |rules: usize| -> Vec<LintIssue> {
            (0..rules)
                .flat_map(|at| issues(&format!("r{at}"), LintSeverity::Warning, 10 - at))
                .collect()
        };
        let exact = lines(&ranked(MAX_RULES));
        assert_eq!(exact.len(), MAX_RULES);
        assert_eq!(exact[MAX_RULES - 1], "3  r7");
        let over = lines(&ranked(MAX_RULES + 2));
        assert_eq!(over.len(), MAX_RULES + 1);
        assert_eq!(over[..MAX_RULES], exact);
        assert_eq!(over[MAX_RULES], "... and 2 more rule(s) (3 warnings)");
    }

    #[test]
    fn the_command_keeps_the_global_flags_and_quotes_paths() {
        assert_eq!(
            lint_command(None, false, "a.akdesign"),
            "akort-design lint a.akdesign"
        );
        assert_eq!(
            lint_command(Some("my dir"), true, "it's.akdesign"),
            "akort-design --root 'my dir' --large-file lint 'it'\\''s.akdesign'"
        );
    }
}
