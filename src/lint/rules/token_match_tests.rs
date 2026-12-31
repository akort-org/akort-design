use std::fmt::Write as _;

use crate::ir::{LintIssue, LintSeverity, ParseMode, ThemeOverlay};
use crate::lint::{LintConfig, RULE_CONSISTENT_RADIUS, generate_fix_plan_with_config, lint_view};
use crate::variables::resolve::{MODE_LIST_VISITS, parse_token_override_value, resolve_tokens};

/// Variables that one lint and fix-plan pass look at to list modes, for one collection of `3 * count` static tokens.
fn visits(count: usize, with_override: bool) -> (usize, usize) {
    let mut source = String::from("design \"D\" version=1 {\n  tokens \"T\" modes=[a, b] {\n");
    for at in 0..count {
        writeln!(source, "    color c{at} = #{at:06x}").expect("write");
        writeln!(source, "    space s{at} = {at}").expect("write");
        writeln!(source, "    radius r{at} = {at}").expect("write");
    }
    source.push_str(
        "  }\n  artboard \"S\" id=\"s\" w=200 h=200 fill=#ffffff {\n    rect \"R\" id=\"r\" x=8 y=8 w=100 h=60 fill=#000000 radius=13\n  }\n}\n",
    );
    let parsed = crate::lang::parse_source(&source, None, ParseMode::Strict).expect("parse");
    let doc = parsed.document;
    let overlay = with_override.then(|| ThemeOverlay {
        token_overrides: [(
            "T.c0".to_owned(),
            parse_token_override_value("#000001", None).expect("override"),
        )]
        .into(),
        ..ThemeOverlay::default()
    });
    let resolved = crate::ir::ResolvedView {
        tokens: resolve_tokens(&doc, overlay.as_ref()).expect("tokens"),
        ..Default::default()
    };
    let config = LintConfig::default();
    let before_lint = MODE_LIST_VISITS.get();
    let _ = lint_view(&doc, &resolved, None, &config);
    let lint_visits = MODE_LIST_VISITS.get() - before_lint;

    let before_fix = MODE_LIST_VISITS.get();
    let style_issue = LintIssue {
        rule: RULE_CONSISTENT_RADIUS.to_owned(),
        severity: LintSeverity::Warning,
        node_id: Some("r".to_owned()),
        file: None,
        line: None,
        message: String::new(),
        fix_hint: None,
    };
    let _ = generate_fix_plan_with_config(&doc, &resolved, &[style_issue], &config);
    let fix_visits = MODE_LIST_VISITS.get() - before_fix;
    (lint_visits, fix_visits)
}

#[test]
fn the_modes_of_a_collection_are_listed_once_per_pass() {
    for with_override in [false, true] {
        for count in [100, 400] {
            let total_vars = 3 * count;
            let (lint_visits, fix_visits) = visits(count, with_override);
            assert_eq!(
                lint_visits, total_vars,
                "lint scanned modes more than once (override={with_override}, count={count})"
            );
            assert_eq!(
                fix_visits, total_vars,
                "fix plan scanned modes more than once (override={with_override}, count={count})"
            );
        }
    }
}
