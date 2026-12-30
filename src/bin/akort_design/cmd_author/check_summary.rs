use std::collections::BTreeMap;
use std::fmt::Write as _;

use akort_design::ir::{LintIssue, LintSeverity};
use akort_design::lint::{LintReport, OverlapGroup, is_style_rule};

use crate::args::ParsedCmd;
use crate::io_util::shell_quote;

/// Examples under a line that stands for several findings.
const EXAMPLES: usize = 2;
/// Overlapping pairs under one parent from which one line stands for all of them.
const GROUPED_PAIRS: usize = 3;

/// Validation and correctness findings with crowded overlaps grouped, then the style hints per rule; `show_all` lists all one by one.
pub(super) fn findings_report(
    validation: &[LintIssue],
    report: &LintReport,
    show_all: bool,
    all_command: &str,
) -> String {
    // A style finding that fails the run, as with `--preset strict`, is never only counted.
    let is_hint =
        |issue: &LintIssue| is_style_rule(&issue.rule) && issue.severity != LintSeverity::Error;
    let crowded = report.overlap_groups.iter();
    let crowded = crowded.filter(|group| !show_all && group.issues.len() >= GROUPED_PAIRS);
    let group_of: BTreeMap<usize, &OverlapGroup> = crowded
        .flat_map(|group| group.issues.iter().map(move |&at| (at, group)))
        .collect();
    let mut out = String::new();
    for issue in validation {
        write_issue(&mut out, issue);
    }
    for (at, issue) in report.issues.iter().enumerate() {
        match group_of.get(&at) {
            Some(group) if group.issues[0] == at => write_group(&mut out, report, group),
            Some(_) => {}
            None if is_hint(issue) => {}
            None => write_issue(&mut out, issue),
        }
    }
    if report.overlaps.truncated {
        let _ = writeln!(
            out,
            "Note: the overlap check stopped at its limit ({} reports), so the overlap and overflow counts are minimums",
            report.overlaps.reports.len()
        );
    }
    let hints: Vec<&LintIssue> = report.issues.iter().filter(|i| is_hint(i)).collect();
    if show_all {
        for issue in hints {
            write_issue(&mut out, issue);
        }
        return out;
    }
    write_hints(&mut out, &hints);
    let hidden = match (group_of.is_empty(), hints.is_empty()) {
        (true, true) => return out,
        (true, false) => "style hint",
        (false, true) => "overlap",
        (false, false) => "overlap and style hint",
    };
    let _ = writeln!(out, "Run `{all_command}` to list every {hidden}");
    out
}

fn write_group(out: &mut String, report: &LintReport, group: &OverlapGroup) {
    let pairs: Vec<&LintIssue> = group.issues.iter().map(|&at| &report.issues[at]).collect();
    let _ = writeln!(
        out,
        "[{}] {:?}: {} children of `{}` overlap ({} pairs){}",
        pairs[0].rule,
        pairs[0].severity,
        group.children,
        group.parent,
        pairs.len(),
        location(group.file.as_deref(), group.line)
    );
    for pair in pairs.iter().take(EXAMPLES) {
        write_example(out, pair);
    }
}

fn write_example(out: &mut String, issue: &LintIssue) {
    let place = location(issue.file.as_deref(), issue.line);
    let _ = writeln!(out, "         {}{place}", issue.message);
}

fn write_hints(out: &mut String, hints: &[&LintIssue]) {
    if hints.is_empty() {
        return;
    }
    let mut by_rule: BTreeMap<&str, Vec<&LintIssue>> = BTreeMap::new();
    for issue in hints {
        by_rule.entry(&issue.rule).or_default().push(issue);
    }
    let mut rules: Vec<(&str, Vec<&LintIssue>)> = by_rule.into_iter().collect();
    // Stable, so equal counts keep the name order of the map.
    rules.sort_by_key(|(_, issues)| std::cmp::Reverse(issues.len()));
    let _ = writeln!(out, "Style hints: {}", hints.len());
    for (rule, issues) in rules {
        let _ = writeln!(out, "  {:>5}  {rule}", issues.len());
        for issue in issues.iter().take(EXAMPLES) {
            write_example(out, issue);
        }
    }
}

fn write_issue(out: &mut String, issue: &LintIssue) {
    let _ = writeln!(
        out,
        "[{}] {:?}: {}{}",
        issue.rule,
        issue.severity,
        issue.message,
        location(issue.file.as_deref(), issue.line)
    );
}

fn location(file: Option<&str>, line: Option<u32>) -> String {
    match (file, line) {
        (Some(file), Some(line)) => format!(" ({file}:{line})"),
        (Some(file), None) => format!(" ({file})"),
        _ => String::new(),
    }
}

/// The `lint` command that lists every finding of `cmd`, with the same view of the file.
pub(super) fn lint_command(cmd: &ParsedCmd, preset: Option<&str>) -> String {
    let mut command = "akort-design".to_owned();
    if let Some(root) = &cmd.root {
        let _ = write!(command, " --root {}", shell_quote(root));
    }
    if cmd.large_file {
        command.push_str(" --large-file");
    }
    let _ = write!(command, " lint {}", shell_quote(cmd.pos(0)));
    let mut option = |flag: &str, value: &str| {
        let _ = write!(command, " {flag} {}", shell_quote(value));
    };
    if let Some(preset) = preset {
        option("--preset", preset);
    }
    for dir in cmd.list("--font-dir") {
        option("--font-dir", &dir);
    }
    for mode in &cmd.theme.modes {
        option("--mode", mode);
    }
    if let Some(theme) = &cmd.theme.theme {
        option("--theme", theme);
    }
    for set in &cmd.theme.sets {
        option("--set", set);
    }
    if let Some(viewport) = &cmd.theme.viewport {
        option("--viewport", viewport);
    }
    command.push_str(" --all");
    command
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::args::{CliAction, parse_args};

    fn issue(rule: &str, severity: LintSeverity, message: &str) -> LintIssue {
        LintIssue {
            rule: rule.to_owned(),
            severity,
            node_id: None,
            file: Some("a.akd".to_owned()),
            line: Some(3),
            message: message.to_owned(),
            fix_hint: None,
        }
    }

    fn report(issues: &[LintIssue], show_all: bool) -> Vec<String> {
        let report = LintReport {
            issues: issues.to_vec(),
            ..LintReport::default()
        };
        lines(&report, show_all)
    }

    fn lines(report: &LintReport, show_all: bool) -> Vec<String> {
        let text = findings_report(&[], report, show_all, "LINT");
        text.lines().map(|line| line.trim().to_owned()).collect()
    }

    fn mixed() -> Vec<LintIssue> {
        let warning = LintSeverity::Warning;
        vec![
            issue("consistent-radius", warning, "r1"),
            issue("consistent-radius", warning, "r2"),
            issue("consistent-radius", warning, "r3"),
            issue("pixel-perfect", warning, "p1"),
            issue("some-new-rule", warning, "real"),
            issue("no-hidden-layers", LintSeverity::Info, "hidden"),
        ]
    }

    #[test]
    fn correctness_comes_first_and_style_is_summarized() {
        assert_eq!(
            report(&mixed(), false),
            [
                "[some-new-rule] Warning: real (a.akd:3)",
                "[no-hidden-layers] Info: hidden (a.akd:3)",
                "Style hints: 4",
                "3  consistent-radius",
                "r1 (a.akd:3)",
                "r2 (a.akd:3)",
                "1  pixel-perfect",
                "p1 (a.akd:3)",
                "Run `LINT` to list every style hint",
            ]
        );
    }

    #[test]
    fn all_lists_every_style_hint_after_the_rest() {
        let lines = report(&mixed(), true);
        assert_eq!(lines.len(), 6);
        assert_eq!(lines[0], "[some-new-rule] Warning: real (a.akd:3)");
        assert_eq!(lines[4], "[consistent-radius] Warning: r3 (a.akd:3)");
    }

    /// A real finding, then `pairs` overlaps under one parent.
    fn overlapping(pairs: usize) -> LintReport {
        let warning = LintSeverity::Warning;
        let mut issues = vec![issue("some-new-rule", warning, "real")];
        let pair = |at| issue("no-overlapping-siblings", warning, &format!("pair {at}"));
        issues.extend((0..pairs).map(pair));
        LintReport {
            overlap_groups: vec![OverlapGroup {
                parent: "Cover".to_owned(),
                file: Some("c.akd".to_owned()),
                line: Some(7),
                children: 3,
                issues: (1..=pairs).collect(),
            }],
            issues,
            ..LintReport::default()
        }
    }

    #[test]
    fn three_overlapping_pairs_of_a_parent_are_one_line() {
        assert_eq!(
            lines(&overlapping(3), false),
            [
                "[some-new-rule] Warning: real (a.akd:3)",
                "[no-overlapping-siblings] Warning: 3 children of `Cover` overlap (3 pairs) (c.akd:7)",
                "pair 0 (a.akd:3)",
                "pair 1 (a.akd:3)",
                "Run `LINT` to list every overlap",
            ]
        );
        let two = lines(&overlapping(2), false);
        assert_eq!(two.len(), 3, "{two:?}");
        assert!(two[1..].iter().all(|line| line.contains("Warning: pair")));
        let all = lines(&overlapping(3), true);
        assert_eq!(all.len(), 4, "{all:?}");
        assert!(all[1..].iter().all(|line| line.contains("Warning: pair")));
    }

    #[test]
    fn a_truncated_overlap_check_is_announced_in_both_forms() {
        let mut report = overlapping(3);
        for show_all in [false, true] {
            report.overlaps.truncated = false;
            let complete = lines(&report, show_all);
            assert!(!complete.iter().any(|line| line.starts_with("Note:")));
            report.overlaps.truncated = true;
            let cut = lines(&report, show_all);
            assert_eq!(cut.len(), complete.len() + 1, "{cut:?}");
            assert!(cut.iter().any(|line| line.contains("counts are minimums")));
        }
    }

    #[test]
    fn a_style_error_is_printed_in_full() {
        let error = issue("consistent-radius", LintSeverity::Error, "strict");
        assert_eq!(
            report(&[error], false),
            ["[consistent-radius] Error: strict (a.akd:3)"]
        );
        assert!(report(&[], false).is_empty());
    }

    #[test]
    fn the_command_keeps_the_flags_and_quotes_paths() {
        let command = |args: &[&str], preset| {
            let args = args.iter().map(|arg| (*arg).to_owned());
            let Ok(CliAction::Run(cmd)) = parse_args(args) else {
                panic!("arguments must parse");
            };
            lint_command(&cmd, preset)
        };
        assert_eq!(
            command(&["check", "a.akd"], None),
            "akort-design lint a.akd --all"
        );
        assert_eq!(
            command(
                &["--root", "my dir", "--large-file", "check", "it's.akd"],
                None
            ),
            "akort-design --root 'my dir' --large-file lint 'it'\\''s.akd' --all"
        );
        assert_eq!(
            command(
                &[
                    "lint",
                    "a.akd",
                    "--mode",
                    "theme=dark",
                    "--viewport",
                    "390x844"
                ],
                Some("recommended")
            ),
            "akort-design lint a.akd --preset recommended --mode 'theme=dark' --viewport 390x844 --all"
        );
    }
}
