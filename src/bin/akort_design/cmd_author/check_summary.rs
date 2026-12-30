use std::collections::BTreeMap;
use std::fmt::Write as _;

use akort_design::ir::{LintIssue, LintSeverity};
use akort_design::lint::is_style_rule;

use crate::args::ParsedCmd;
use crate::io_util::shell_quote;

const EXAMPLES_PER_RULE: usize = 2;

/// Correctness findings in full, then the style hints: per rule, or one by one with `show_all`.
pub(super) fn findings_report(issues: &[LintIssue], show_all: bool, all_command: &str) -> String {
    // A style finding that fails the run, as with `--preset strict`, is never only counted.
    let (hints, findings): (Vec<&LintIssue>, Vec<&LintIssue>) = issues
        .iter()
        .partition(|issue| is_style_rule(&issue.rule) && issue.severity != LintSeverity::Error);
    let mut out = String::new();
    for issue in findings {
        write_issue(&mut out, issue);
    }
    if hints.is_empty() {
        return out;
    }
    if show_all {
        for issue in hints {
            write_issue(&mut out, issue);
        }
        return out;
    }

    let mut by_rule: BTreeMap<&str, Vec<&LintIssue>> = BTreeMap::new();
    for issue in &hints {
        by_rule.entry(&issue.rule).or_default().push(issue);
    }
    let mut rules: Vec<(&str, Vec<&LintIssue>)> = by_rule.into_iter().collect();
    // Stable, so equal counts keep the name order of the map.
    rules.sort_by_key(|(_, issues)| std::cmp::Reverse(issues.len()));
    let _ = writeln!(out, "Style hints: {}", hints.len());
    for (rule, issues) in rules {
        let _ = writeln!(out, "  {:>5}  {rule}", issues.len());
        for issue in issues.iter().take(EXAMPLES_PER_RULE) {
            let _ = writeln!(out, "         {}{}", issue.message, location(issue));
        }
    }
    let _ = writeln!(out, "Run `{all_command}` to list every style hint");
    out
}

fn write_issue(out: &mut String, issue: &LintIssue) {
    let _ = writeln!(
        out,
        "[{}] {:?}: {}{}",
        issue.rule,
        issue.severity,
        issue.message,
        location(issue)
    );
}

fn location(issue: &LintIssue) -> String {
    match (&issue.file, issue.line) {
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
        let report = findings_report(issues, show_all, "LINT");
        report.lines().map(|line| line.trim().to_owned()).collect()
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
